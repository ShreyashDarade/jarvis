// Jarvis window. Talks only to the local API; every value shown comes from it.
(() => {
"use strict";
const TOKEN = window.JARVIS_TOKEN;
const $ = (id) => document.getElementById(id);
const S = { state: null, models: [], run: null, view: "pill", lines: new Map(), lastFrame: null, rec: null, ws: null, said: false, step: 1 };

// ---------- api ----------
async function api(path, method = "GET", body) {
  const opt = { method, headers: { "x-jarvis-token": TOKEN } };
  if (body !== undefined) { opt.body = JSON.stringify(body); opt.headers["content-type"] = "application/json"; }
  const r = await fetch(path, opt);
  const t = await r.text();
  let v = {};
  try { v = t ? JSON.parse(t) : {}; } catch { v = { error: t }; }
  if (!r.ok) throw new Error(v.error || String(r.status));
  return v;
}
// Every click in this window and every page error goes to the day's log (stage "ui").
// Only labels and places are sent, never what is typed into a field.
function uiLog(kind, what, place = "") {
  fetch("/api/ui-log", { method: "POST", keepalive: true, headers: { "x-jarvis-token": TOKEN, "content-type": "application/json" }, body: JSON.stringify({ kind, what: String(what).slice(0, 160), place: String(place).slice(0, 80) }) }).catch(() => {});
}
document.addEventListener("click", (e) => {
  const el = e.target.closest("button, a, select, input, textarea, label, [role=button], .tab, summary");
  if (!el) return;
  const typed = el.matches("input:not([type=checkbox]):not([type=radio]):not([type=button]), textarea, select");
  const name = el.getAttribute("aria-label") || (typed ? "" : el.textContent.trim().replace(/\s+/g, " ").slice(0, 60)) || el.placeholder || el.id || el.tagName.toLowerCase();
  const place = el.closest("[data-panel]")?.dataset.panel || (el.closest(".setup") ? "setup" : el.closest(".rail, nav") ? "rail" : el.closest(".bar, header") ? "bar" : "");
  uiLog("click", `${el.tagName.toLowerCase()}${el.id ? "#" + el.id : ""} "${name}"${el.type === "checkbox" ? (el.checked ? " on" : " off") : ""}`, place);
}, true);
window.addEventListener("error", (e) => uiLog("error", `${e.message} at ${(e.filename || "").split("/").pop()}:${e.lineno}`));
window.addEventListener("unhandledrejection", (e) => uiLog("error", `unhandled: ${e.reason?.message || e.reason}`));

function toHost(msg) { try { window.ipc.postMessage(msg); } catch { api("/api/window", "POST", { action: msg }).catch(() => {}); } }
function toast(text, ms = 3400) {
  const t = $("toast"); t.textContent = text; t.hidden = false;
  clearTimeout(toast.h); toast.h = setTimeout(() => (t.hidden = true), ms);
}
const money = (v) => "$" + (v || 0).toFixed((v || 0) < 1 ? 3 : 2);
const esc = (s) => String(s ?? "").replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));

// ---------- view ----------
function setView(v) {
  S.view = v; document.documentElement.dataset.view = v;
  $("toggle-view").setAttribute("aria-label", v === "pill" ? "Open the console (Ctrl+E)" : "Close the console (Ctrl+E)");
  if (v === "console") requestAnimationFrame(marks); else requestAnimationFrame(syncPill);
}
// In pill view the window is exactly as tall as the bar: it grows a steps row while a task runs.
function syncPill() {
  if (S.view !== "pill") return;
  const h = Math.ceil($("bar").getBoundingClientRect().height);
  if (h && h !== syncPill.last) { syncPill.last = h; toHost("pill:" + h); }
}
new ResizeObserver(syncPill).observe($("bar"));
window.jarvisView = setView;
window.jarvisFocus = () => $("ask").focus();
$("toggle-view").onclick = () => { if (S.view === "pill") { setView("console"); toHost("expand"); } else { setView("pill"); toHost("compact"); } };
$("hide").onclick = () => toHost("hide");
$("quit").onclick = () => toHost("quit");
$("grip").addEventListener("mousedown", (e) => { if (e.button === 0) toHost("drag"); });
document.addEventListener("keydown", (e) => {
  const k = e.key.toLowerCase();
  if (e.ctrlKey && !e.shiftKey && k === "e") { e.preventDefault(); $("toggle-view").click(); }
  if (e.ctrlKey && !e.shiftKey && k === "d") { e.preventDefault(); startMic(); }
});

// ---------- status ----------
function status(state, label) { $("orb").dataset.state = state; $("state-label").textContent = label; }
function idleStatus() {
  const st = S.state;
  if (!st) return status("idle", "connecting");
  if (!st.setup) return status("idle", "setup needed");
  if (!st.role_labels?.actor) return status("error", "no model");
  status("ready", "ready");
}

// ---------- tasks ----------
$("ask").addEventListener("input", () => $("ask").classList.remove("heard"));
async function sendTask(queue) {
  const text = $("ask").value.trim();
  if (!text) return;
  try {
    const r = await api("/api/task", "POST", { text, queue, target: $("bind").value || undefined });
    $("ask").value = "";
    if (r.steered) toast("Added to the running task");
    else if (r.queued) toast(`Queued: it runs after the current task (${r.queued} waiting)`);
  } catch (err) { toast(err.message, 5200); }
}
$("ask-form").addEventListener("submit", (e) => { e.preventDefault(); sendTask(false); });
// Shift+Enter: run after the current task instead of changing it.
$("ask").addEventListener("keydown", (e) => { if (e.key === "Enter" && e.shiftKey) { e.preventDefault(); sendTask(true); } });
// "Work in": tie the next task to one open window.
async function bindFill() {
  try {
    const v = await api("/api/windows"), sel = $("bind"), cur = sel.value;
    sel.innerHTML = '<option value="">the window I used last</option>' + v.windows.map((w) => `<option value="${esc(w.title)}">${esc(w.title.slice(0, 60))} · ${esc(w.process.replace(/\.exe$/i, ""))}</option>`).join("");
    sel.value = cur;
  } catch {}
}
$("bind").addEventListener("focus", bindFill);
$("bind").addEventListener("mousedown", bindFill);
$("stop").onclick = () => api("/api/stop", "POST").catch(() => {});

// ---------- live feed ----------
function feedAdd(li) { $("ledger-empty").hidden = true; $("ledger").appendChild(li); li.scrollIntoView({ block: "nearest" }); }
function lineEl(key) {
  let li = S.lines.get(key);
  if (!li) {
    li = document.createElement("li");
    li.innerHTML = '<span class="t"></span><span class="ms"></span><span class="d"></span>';
    S.lines.set(key, li); feedAdd(li);
  }
  return li;
}
$("ledger-clear").onclick = () => { $("ledger").innerHTML = ""; S.lines.clear(); $("ledger-empty").hidden = false; };

// ---------- live steps under the bar ----------
function stripShow(on) {
  clearTimeout(stripShow.h);
  $("strip").hidden = !on;
  requestAnimationFrame(syncPill);
}
function stripNow(text, s = "running") { $("now-text").textContent = text; $("now").dataset.s = s; }
function stripStep(key, d) {
  let li = document.getElementById("st-" + key);
  if (!li) {
    li = document.createElement("li"); li.id = "st-" + key;
    li.innerHTML = '<span class="t"></span><span class="ms"></span>';
    $("steps").appendChild(li);
    while ($("steps").children.length > 4) $("steps").firstElementChild.remove();
  }
  if (d.text) li.querySelector(".t").textContent = d.text;
  li.dataset.s = d.status;
  if (d.status !== "running" && d.status !== "ok" && d.detail) li.querySelector(".t").textContent = `${li.querySelector(".t").textContent} — ${d.detail}`;
  if (d.ms !== undefined) li.querySelector(".ms").textContent = d.ms + " ms";
}
const CAPTION = [[/^(double-|triple-)?click/, "Clicking"], [/^type/, "Typing"], [/^press/, "Pressing"], [/^open/, "Opening"], [/^scroll/, "Scrolling"], [/^drag/, "Dragging"], [/^set /, "Filling in"], [/^paste/, "Pasting"], [/^read/, "Reading"], [/^list/, "Listing"], [/^write/, "Writing"], [/^copy/, "Copying"], [/^move /, "Moving"], [/^recycle/, "Recycling"], [/^find/, "Finding"], [/^wait/, "Waiting"]];
function caption(t) {
  for (const [re, w] of CAPTION) if (re.test(t)) return w + t.replace(re, "").replace(/^\s*/, " ");
  return t.charAt(0).toUpperCase() + t.slice(1);
}

function onLine(d) {
  const key = `${d.run}-${d.turn}-${d.i}`;
  if (d.text) S.lines.set("txt:" + key, d.text);
  const txt = d.text || S.lines.get("txt:" + key) || "";
  // Spoken lines and the closing line show on top of the strip, not in the step list.
  if (!/^(say|done|note)\b/.test(txt)) stripStep(key, d);
  if (d.status === "running" && d.text && !/^(done|say)/.test(d.text)) stripNow(caption(d.text) + "…");
  const li = lineEl(`${d.run}:${d.turn}:${d.i}`);
  if (d.text) li.querySelector(".t").textContent = d.text;
  li.dataset.s = d.status;
  if (d.ms !== undefined) li.querySelector(".ms").textContent = d.ms + " ms";
  const quiet = /^(done|said|noted|pointed|cleared drawings)$/;
  li.querySelector(".d").textContent = d.status === "running" ? "" : d.status === "ok" ? (quiet.test(d.detail || "") ? "" : d.detail || "") : d.detail || "";
  if (d.status === "running") status("working", "working");
}

function drawFrame(d) {
  S.lastFrame = d;
  const img = $("frame-img");
  img.onload = marks;
  img.src = "data:image/jpeg;base64," + d.jpeg;
  $("frame-empty").hidden = true;
  $("sight-meta").textContent = `turn ${d.turn} · ${d.w}×${d.h} · ${d.age_ms} ms old`;
  $("st-turn").textContent = d.turn;
  $("st-els").textContent = d.elements.length;
}
function marks() {
  const d = S.lastFrame, img = $("frame-img"), svg = $("frame-marks");
  if (!d || !img.naturalWidth) return;
  const box = img.getBoundingClientRect(), host = $("frame").getBoundingClientRect();
  Object.assign(svg.style, { left: box.left - host.left + "px", top: box.top - host.top + "px", width: box.width + "px", height: box.height + "px" });
  svg.setAttribute("viewBox", d.grid ? "0 0 1000 1000" : `0 0 ${d.w} ${d.h}`);
  svg.setAttribute("preserveAspectRatio", "none");
  const r = d.grid ? 6 : Math.max(3.5, d.w / 260);
  svg.innerHTML = d.elements.map((e) => `<circle class="el" cx="${e.x}" cy="${e.y}" r="${r}"/>`).join("");
}
window.addEventListener("resize", marks);

function onRunStart(d) {
  S.run = d.run;
  $("run-head").hidden = false;
  $("run-task").textContent = d.task;
  const mode = { auto: "act", guide: "guide only", dry_run: "plan only" }[d.mode] || d.mode;
  $("run-meta").textContent = [mode, d.model && `${d.model.provider} · ${d.model.model}`, d.bound && `window: ${d.bound}`].filter(Boolean).join("  ·  ");
  $("st-model").textContent = d.model ? d.model.model : "–";
  $("st-ttft").textContent = "–"; $("st-tok").textContent = "–";
  const sep = document.createElement("li"); sep.className = "sep";
  sep.textContent = new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" }) + "  " + d.task.slice(0, 90);
  feedAdd(sep);
  $("stop").hidden = false;
  S.said = false;
  $("steps").innerHTML = "";
  stripNow("Looking at " + (d.bound ? d.bound : "the screen") + "…");
  $("strip-meta").textContent = [d.model && d.model.model, mode !== "act" && mode].filter(Boolean).join("  ·  ");
  stripShow(true);
  status("thinking", "looking");
}
function onRunEnd(d) {
  const li = document.createElement("li");
  li.className = "end" + (d.status === "done" ? "" : " bad");
  li.innerHTML = `<span class="t"></span><span class="d"></span>`;
  li.querySelector(".t").textContent = d.summary;
  li.querySelector(".d").textContent = `${d.status} · ${d.seconds.toFixed(1)} s · ${d.turns} turn${d.turns === 1 ? "" : "s"} · session ${money(d.session_usd)}`;
  feedAdd(li);
  $("stop").hidden = true;
  S.run = null;
  idleStatus();
  const ok = d.status === "done";
  if (!S.said || !ok) stripNow(d.summary || (ok ? "Done." : "Stopped."), ok ? "done" : "bad");
  $("strip-meta").textContent = `${ok ? "done" : d.status} · ${d.seconds.toFixed(1)} s · ${d.turns} turn${d.turns === 1 ? "" : "s"} · session ${money(d.session_usd)}`;
  stripShow(true);
  stripShow.h = setTimeout(() => { if (!S.run) stripShow(false); }, ok ? 7000 : 12000);
  // Speak once: the model's own spoken line if it gave one, else the summary.
  if (ok && d.summary && !S.said) speak(d.summary);
  if (!ok && S.view === "console") toast(d.summary, 6000);
}

// ---------- voice (provider APIs; microphone captured here) ----------
async function speak(text) {
  const st = S.state;
  // Without a voice model the server speaks with a Windows voice on this PC.
  if (!st?.settings?.speak_replies || !text) return;
  try { await new Audio(`/api/speak?t=${TOKEN}&q=${encodeURIComponent(text.slice(0, 1200))}`).play(); } catch {}
}
function wav(chunks, rate) {
  const n = chunks.reduce((a, c) => a + c.length, 0);
  const buf = new ArrayBuffer(44 + n * 2), v = new DataView(buf);
  const w = (o, s) => [...s].forEach((c, i) => v.setUint8(o + i, c.charCodeAt(0)));
  w(0, "RIFF"); v.setUint32(4, 36 + n * 2, true); w(8, "WAVE"); w(12, "fmt ");
  v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true); v.setUint32(24, rate, true);
  v.setUint32(28, rate * 2, true); v.setUint16(32, 2, true); v.setUint16(34, 16, true); w(36, "data"); v.setUint32(40, n * 2, true);
  let o = 44;
  for (const c of chunks) for (let i = 0; i < c.length; i++, o += 2) v.setInt16(o, Math.max(-1, Math.min(1, c[i])) * 0x7fff, true);
  return new Blob([buf], { type: "audio/wav" });
}
// Open the model connection while the owner is still typing or about to speak.
function warm() {
  const n = Date.now();
  if (n - (S.warmAt || 0) < 20000) return;
  S.warmAt = n;
  api("/api/warm", "POST").catch(() => {});
}
$("ask").addEventListener("focus", warm);
$("ask").addEventListener("input", warm);
async function startMic() {
  if (S.rec) return stopMic(true);
  warm();
  if (!S.state?.role_labels?.stt && !S.state?.local_stt) { toast("Add an OpenAI, Groq, Gemini or Mistral key in Models to talk to Jarvis."); return; }
  if (S.state.live_voice && S.state.role_labels?.stt) return startLive();
  return startUpload();
}
function micUi(on) {
  $("mic").setAttribute("aria-pressed", on ? "true" : "false");
  $("ask-form").classList.toggle("listening", on);
  if (!on) for (const i of $("level").children) i.style.setProperty("--v", 0);
}
function levels(block) {
  let sum = 0; for (let i = 0; i < block.length; i++) sum += block[i] * block[i];
  const rms = Math.sqrt(sum / block.length);
  const bars = $("level").children, v = Math.min(1, rms * 9);
  for (let i = 0; i < bars.length; i++) bars[i].style.setProperty("--v", Math.max(0, v - Math.abs(i - 2) * 0.18 + Math.random() * 0.08).toFixed(2));
  return rms;
}
// Live: 24 kHz 16-bit audio goes to Jarvis as it is spoken; words come back while you talk and the
// task starts the moment you stop. Stays open until muted, or after 90 s with no speech.
async function startLive() {
  try {
    const ctx = new AudioContext({ sampleRate: 24000 });
    await ctx.audioWorklet.addModule("/mic-worklet.js");
    const stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true, channelCount: 1 } });
    const node = new AudioWorkletNode(ctx, "mic", { processorOptions: { block: 960 } });
    const rec = { live: true, ctx, stream, node, lastVoice: performance.now() };
    S.rec = rec;
    // Every frame goes to the speech service, whose own voice detection decides what is speech.
    // (A local level gate saved a little cost but dropped quietly spoken requests.)
    node.port.onmessage = (e) => {
      const f = e.data, rms = levels(f);
      if (rms > 0.01) rec.lastVoice = performance.now();
      else if (performance.now() - rec.lastVoice > 90000) { stopMic(); toast("Microphone muted after 90 s of quiet"); return; }
      const pcm = new Int16Array(f.length);
      for (let i = 0; i < f.length; i++) pcm[i] = Math.max(-1, Math.min(1, f[i])) * 0x7fff;
      if (S.ws && S.ws.readyState === 1) S.ws.send(pcm.buffer);
    };
    ctx.createMediaStreamSource(stream).connect(node);
    micUi(true);
    status("listening", "listening");
  } catch (err) { toast("Microphone: " + err.message, 5200); stopMic(); }
}
// Other speech providers: record one utterance, then send it.
async function startUpload() {
  try {
    const ctx = new AudioContext({ sampleRate: 16000 });
    await ctx.audioWorklet.addModule("/mic-worklet.js");
    const stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true, channelCount: 1 } });
    const node = new AudioWorkletNode(ctx, "mic", { processorOptions: { block: 320 } });
    const rec = { live: false, ctx, stream, node, chunks: [], pre: [], speaking: false, silentMs: 0, heardMs: 0, floor: 0.008, started: performance.now() };
    S.rec = rec;
    node.port.onmessage = (e) => {
      const block = e.data, rms = levels(block);
      if (!rec.speaking) {
        rec.floor = rec.floor * 0.95 + Math.min(rms, 0.05) * 0.05;
        rec.pre.push(block); if (rec.pre.length > 15) rec.pre.shift();
        if (rms > Math.max(0.015, rec.floor * 3.2)) { rec.speaking = true; rec.chunks.push(...rec.pre); status("listening", "hearing you"); }
        else if (performance.now() - rec.started > 8000) stopMic(false);
      } else {
        rec.chunks.push(block); rec.heardMs += 20;
        rec.silentMs = rms < Math.max(0.012, rec.floor * 2.2) ? rec.silentMs + 20 : 0;
        if (rec.silentMs > 700 || rec.heardMs > 30000) stopMic(true);
      }
    };
    ctx.createMediaStreamSource(stream).connect(node);
    micUi(true);
    status("listening", "speak now");
  } catch (err) { toast("Microphone: " + err.message, 5200); stopMic(false); }
}
async function stopMic(send) {
  const rec = S.rec; if (!rec) return; S.rec = null;
  micUi(false);
  try { rec.stream.getTracks().forEach((t) => t.stop()); rec.node.disconnect(); await rec.ctx.close(); } catch {}
  if (rec.live) {
    if (S.ws && S.ws.readyState === 1) S.ws.send(JSON.stringify({ type: "mic", on: false }));
    if (!S.run) idleStatus();
    return;
  }
  if (!send || !rec.speaking || rec.chunks.length < 10) { if (!S.run) idleStatus(); return; }
  $("mic").classList.add("busy"); status("thinking", "transcribing");
  try {
    const r = await fetch("/api/voice", { method: "POST", headers: { "x-jarvis-token": TOKEN, "x-jarvis-autorun": "1", "content-type": "audio/wav" }, body: wav(rec.chunks, 16000) });
    const v = await r.json();
    if (!r.ok) throw new Error(v.error || r.status);
    if (!v.text) toast("Nothing heard");
    else if (v.task?.error) toast(v.task.error, 5200);
    $("ask").value = "";
  } catch (err) { toast("Speech: " + err.message, 5200); }
  finally { $("mic").classList.remove("busy"); if (!S.run) idleStatus(); }
}
$("mic").onclick = () => startMic();

// ---------- models ----------
// Every model the keys unlock is a card. Each role shows the card in use with that model's own
// settings (only the ones it takes: a GPT-4.1 has no reasoning setting, a GPT-6 has levels, a
// realtime model hears and sees by itself); "Change" lays out every card that fits the role.
const FIT = {
  router: (m) => m.chat && !m.deprecated && (m.vision === "yes" || m.vision === "likely"),
  actor: (m) => m.chat && !m.deprecated && (m.vision === "yes" || m.vision === "likely"),
  fallback: (m) => m.chat && !m.deprecated && (m.vision === "yes" || m.vision === "likely"),
  stt: (m) => m.stt || m.realtime || m.live,
  tts: (m) => m.tts,
};
const ROLES = [
  ["actor", "Acts", "Sees the screen and decides each step."],
  ["fallback", "Backup", "Takes over if the first model fails."],
  ["router", "Checks", "Confirms done and rates risky steps."],
  ["stt", "Hears you", "Decides how your voice becomes action."],
  ["tts", "Speaks", "Reads replies aloud (off unless you turn it on)."],
];
const KIND = {
  realtime: ["Hears and sees", "Hears you and sees the screen itself, then acts. No transcription step."],
  live: ["Hears, hands over", "Hears you, then hands the work with a screenshot to {acting}, which acts."],
  transcribe: ["Words first", "Turns your speech into words; {acting} then reads the screen and acts."],
  chat: ["", ""],
  voice: ["Voice", "Reads replies aloud."],
};
const LEVEL_NAME = { off: "off", none: "none", minimal: "minimal", low: "low", medium: "medium", high: "high", xhigh: "x-high", max: "max" };
S.pick = null; S.pickQ = "";

function allModels() {
  return S.models.filter((p) => p.ok && !p.blocked).flatMap((p) => p.models.map((m) => ({ ...m, pname: p.name.replace(" (this PC)", "") })));
}
function actingName() { return S.state.voice_front?.acting || S.state.role_labels.actor?.model || "the acting model"; }
function priceText(m) {
  const pr = m.profile || {};
  if (pr.audio_min) return `$${pr.audio_min}/min audio`;
  if (m.price) return `$${m.price[0]} in · $${m.price[1]} out /1M`;
  return "price not published";
}
function chips(m) {
  const p = m.profile || {}, out = [];
  if (p.sees) out.push(["Sees the screen", "on"]);
  if (p.hears) out.push(["Hears you", "on"]);
  if (m.chat || p.levels?.length) out.push(p.levels?.length ? [`Reasoning ${LEVEL_NAME[p.levels[0]]}–${LEVEL_NAME[p.levels[p.levels.length - 1]]}`, "on"] : ["No reasoning setting", "off"]);
  if (p.fast_ok) out.push(["Fast mode", "on"]);
  if (p.ws_ok) out.push(["WebSocket", "on"]);
  if (p.cache_kind) out.push([`Cache: ${p.cache_kind}`, "on"]);
  return out.map(([t, c]) => `<li class="${c}">${esc(t)}</li>`).join("");
}
function cardHtml(m, role, current) {
  const p = m.profile || {}, k = KIND[p.kind] || KIND.chat;
  const flow = role === "stt" && k[1] ? `<p class="flow"><b>${esc(k[0])}</b> ${esc(k[1].replace("{acting}", actingName()))}</p>` : "";
  const lat = p.latency_ms != null ? ` · first reply ${(p.latency_ms / 1000).toFixed(2)} s (${p.latency_n} use${p.latency_n === 1 ? "" : "s"})` : "";
  const name = ROLES.find((r) => r[0] === role)[1];
  return `<article class="mcard${current ? " sel" : ""}" data-k="${esc(m.provider + "|" + m.id)}">
    <header><b>${esc(m.id)}</b><span>${esc(m.pname)}</span></header>
    ${flow}
    <ul class="chips">${chips(m)}</ul>
    <div class="meta">${esc(priceText(m) + lat)}</div>
    ${current ? tuneHtml(m) : `<button class="btn" type="button" data-use>Use for ${esc(name)}</button>`}
  </article>`;
}
function tuneHtml(m) {
  const p = m.profile || {}, rows = [];
  if (m.chat || p.kind === "realtime") {
    rows.push(p.levels?.length
      ? `<div class="trow"><span>Reasoning</span><div class="seg small" data-t="reasoning">${p.levels.map((l) => `<button type="button" role="radio" aria-checked="${l === p.level}" data-v="${esc(l)}">${esc(LEVEL_NAME[l] || l)}</button>`).join("")}</div></div>`
      : `<div class="trow"><span>Reasoning</span><em>This model takes no reasoning setting, so none is sent.</em></div>`);
  }
  if (p.fast_ok) rows.push(`<div class="trow"><span>Fast mode</span><label class="switch"><input type="checkbox" data-t="fast"${p.fast ? " checked" : ""} aria-label="Fast mode for ${esc(m.id)}"><span></span></label><em>Faster first reply, twice the token price.</em></div>`);
  if (p.ws_ok) rows.push(`<div class="trow"><span>Connection</span><div class="seg small" data-t="ws"><button type="button" role="radio" aria-checked="${p.ws}" data-v="true">WebSocket</button><button type="button" role="radio" aria-checked="${!p.ws}" data-v="false">HTTP</button></div></div>`);
  if (p.cache_ctl) rows.push(`<div class="trow"><span>Cache</span><label class="switch"><input type="checkbox" data-t="cache"${p.cache ? " checked" : ""} aria-label="Cache instructions for ${esc(m.id)}"><span></span></label><em>Keeps Jarvis's fixed instructions cached (${esc(p.cache_kind)}).</em></div>`);
  if (p.learned?.length) rows.push(`<div class="trow"><span>Learned</span><em>Refused reasoning ${esc(p.learned.join(", "))}; not offered.</em></div>`);
  rows.push(`<p class="adapt">${esc(p.summary || "")}</p>`);
  if (p.custom) rows.push(`<button class="btn small" type="button" data-reset>Back to this model's defaults</button>`);
  return `<div class="tune">${rows.join("")}</div>`;
}
async function setPref(m, patch) {
  try {
    const v = await api("/api/model-prefs", "POST", { provider: m.provider, model: m.id, ...patch });
    S.state = v.state; S.models = v.models; render();
  } catch (e) { toast(e.message, 5200); }
}
function wireCard(el, m, role) {
  const use = el.querySelector("[data-use]");
  if (use) use.onclick = async () => {
    try {
      S.state = await api("/api/roles", "POST", { role, provider: m.provider, model: m.id });
      S.pick = null; render(); toast(`${ROLES.find((r) => r[0] === role)[1]}: ${m.id}`);
    } catch (e) { toast(e.message, 5200); }
  };
  for (const b of el.querySelectorAll('[data-t="reasoning"] button')) b.onclick = () => setPref(m, { reasoning: b.dataset.v });
  for (const b of el.querySelectorAll('[data-t="ws"] button')) b.onclick = () => setPref(m, { ws: b.dataset.v === "true" });
  const f = el.querySelector('input[data-t="fast"]'); if (f) f.onchange = () => setPref(m, { fast: f.checked });
  const c = el.querySelector('input[data-t="cache"]'); if (c) c.onchange = () => setPref(m, { cache: c.checked });
  const r = el.querySelector("[data-reset]"); if (r) r.onclick = () => setPref(m, { reset: true });
}
function rolesRender(target = "roles") {
  const st = S.state, all = allModels(), box = $(target);
  box.innerHTML = "";
  for (const [key, title, help] of ROLES) {
    const list = all.filter(FIT[key]), cur = st.roles[key];
    const curM = cur && list.find((m) => m.provider === cur.provider && m.id === cur.model);
    const row = document.createElement("section"); row.className = "rolerow";
    const open = S.pick === key + "@" + target;
    row.innerHTML = `<div class="rolehead"><h3>${title}</h3><p>${help}</p>
        ${list.length > 1 ? `<button class="btn small" type="button" data-pick aria-expanded="${open}">${open ? "Close" : `Change · ${list.length} models`}</button>` : ""}</div>
      <div class="rolecur">${curM ? cardHtml(curM, key, true) : `<span class="none">${key === "stt" ? "Needs an OpenAI, Groq, Gemini or Mistral key." : key === "tts" ? "Needs an OpenAI key." : "Add a key below."}</span>`}</div>`;
    if (curM) wireCard(row.querySelector(".mcard"), curM, key);
    const pb = row.querySelector("[data-pick]");
    if (pb) pb.onclick = () => { S.pick = open ? null : key + "@" + target; S.pickQ = ""; render(); };
    if (open) {
      const pick = document.createElement("div"); pick.className = "picker";
      pick.innerHTML = `<input type="search" placeholder="Filter ${list.length} models" aria-label="Filter models" value="${esc(S.pickQ)}"><div class="mgrid"></div>`;
      const grid = pick.querySelector(".mgrid"), q = pick.querySelector("input");
      const order = { realtime: 0, live: 1, transcribe: 2 };
      const sorted = [...list].sort((a, b) => (order[a.profile?.kind] ?? 3) - (order[b.profile?.kind] ?? 3)
        || ((a.profile?.latency_ms ?? 1e9) - (b.profile?.latency_ms ?? 1e9)) || a.id.localeCompare(b.id));
      const fill = () => {
        const words = S.pickQ.toLowerCase().split(/\s+/).filter(Boolean);
        grid.innerHTML = "";
        for (const m of sorted) {
          if (curM && m.provider === curM.provider && m.id === curM.id) continue;
          // The backup must differ from the acting model.
          if (key === "fallback" && st.roles.actor && m.provider === st.roles.actor.provider && m.id === st.roles.actor.model) continue;
          if (words.some((w) => !(m.id + " " + m.pname + " " + (m.profile?.kind || "")).toLowerCase().includes(w))) continue;
          grid.insertAdjacentHTML("beforeend", cardHtml(m, key, false));
          wireCard(grid.lastElementChild, m, key);
        }
        if (!grid.children.length) grid.innerHTML = `<p class="none">No model matches.</p>`;
      };
      q.oninput = () => { S.pickQ = q.value; fill(); };
      fill();
      row.appendChild(pick);
      setTimeout(() => q.focus(), 0);
    }
    box.appendChild(row);
  }
}
function providersRender() {
  const tb = $("providers"); tb.innerHTML = "";
  for (const p of S.models) {
    const tr = document.createElement("tr");
    const seeing = p.models.filter((m) => m.vision === "yes" || m.vision === "likely").length;
    const voice = p.models.filter((m) => m.stt || m.tts).length;
    let st;
    if (p.ok && p.blocked) st = `<span class="st err">${p.models.length} models listed, but calls are refused: ${esc(p.blocked.replace(/[.\s]+$/, ""))}. Add credit or a new key.</span>`;
    else if (p.ok) st = `<span class="st ok">${p.models.length} models · ${seeing} can see${voice ? ` · ${voice} voice` : ""} · ${p.latency_ms} ms</span>`;
    else if (p.error) st = `<span class="st err">${esc(p.error)}</span>`;
    else st = `<span class="st">${p.local ? "not running on this PC" : "no key"}</span>`;
    const list = p.models.length
      ? `<details><summary>${p.models.length} models</summary><div class="mlist">${p.models.map((m) =>
          `<span class="mtag${FIT.actor(m) ? " v" : ""}">${esc(m.id)}${m.profile?.sees ? "<b>sees</b>" : ""}${m.profile?.hears ? "<b>hears</b>" : ""}${m.tts ? "<b>speaks</b>" : ""}</span>`).join("")}</div></details>` : "";
    const src = p.key_source === "environment" ? "from environment" : p.key_source === "saved" ? "saved on this PC, encrypted" : "";
    const key = p.local
      ? `<span class="st">runs locally; no key</span>`
      : `<div class="keyrow"><input type="password" spellcheck="false" aria-label="${esc(p.name)} API key" placeholder="${p.configured ? esc(`${p.key_hint} · ${src}`) : "paste an API key"}">
          <button class="btn primary" data-a="save">${p.configured ? "Replace" : "Add"}</button>
          ${p.key_source === "saved" ? '<button class="btn" data-a="del">Remove</button>' : ""}</div>`;
    tr.innerHTML = `<td>${esc(p.name.replace(" (this PC)", ""))}${p.local ? '<span class="local">on this PC</span>' : ""}</td><td>${st}${list}</td><td>${key}</td>`;
    const input = tr.querySelector("input"), save = tr.querySelector('[data-a="save"]'), del = tr.querySelector('[data-a="del"]');
    if (save) {
      save.onclick = async () => {
        if (!input.value.trim()) { input.focus(); return; }
        save.disabled = true; save.textContent = "Checking";
        try { await api("/api/keys", "POST", { provider: p.id, key: input.value.trim() }); input.value = ""; toast(`${p.name}: key accepted`); await load(); }
        catch (e) { toast(e.message, 6500); save.disabled = false; save.textContent = p.configured ? "Replace" : "Add"; }
      };
      input.addEventListener("keydown", (e) => { if (e.key === "Enter") save.click(); });
    }
    if (del) del.onclick = async () => { await api("/api/keys", "DELETE", { provider: p.id }); await load(); };
    tb.appendChild(tr);
  }
}
$("refresh-models").onclick = async () => {
  const b = $("refresh-models"); b.disabled = true; b.textContent = "Checking";
  try { const v = await api("/api/models/refresh", "POST"); S.state = v.state; S.models = v.models; render(); }
  finally { b.disabled = false; b.textContent = "Check again"; }
};

// ---------- permissions, memory, settings ----------
const MODE_HELP = {
  auto: "Jarvis acts within the permissions you set.",
  guide: "Jarvis never acts. It points, draws and explains on screen.",
  dry_run: "Jarvis plans each step and shows it, without doing it.",
};
function seg(id, attr, value, onPick) {
  for (const b of $(id).querySelectorAll("button")) {
    b.setAttribute("aria-checked", String(b.dataset[attr] === value));
    b.onclick = () => onPick(b.dataset[attr]);
  }
}
async function saveSettings(patch) { try { S.state = await api("/api/settings", "POST", patch); render(); } catch (e) { toast(e.message); } }
function settingsRender() {
  const st = S.state, s = st.settings, pol = s.policy;
  if (st.setup) $("grant-text").textContent = `Set once by ${st.setup.user || "this user"} on ${new Date(st.setup.granted_at).toLocaleDateString([], { day: "numeric", month: "long", year: "numeric" })}. Jarvis does not ask again; run setup to change them.`;
  const row = (title, sub, on) => `<div class="row"><div><b>${title}</b><span>${sub}</span></div><span class="pill-flag${on ? " on" : ""}">${on ? "allowed" : "off"}</span></div>`;
  $("policy-sheet").innerHTML =
    row("See the screen, use the mouse and keyboard, open apps", "Always on", true) +
    row("Send, delete, pay, install and close", pol.allow_consequential ? "Done without asking" : "Skipped and logged", pol.allow_consequential) +
    row("Run PowerShell commands", pol.allow_commands ? "Done without asking" : "Skipped and logged", pol.allow_commands) +
    row("Send windows that look like they hold secrets", pol.send_sensitive_windows ? "Sent like any window" : "Task stops instead", pol.send_sensitive_windows);
  seg("mode-seg", "mode", s.mode, (m) => saveSettings({ mode: m }));
  $("mode-help").textContent = MODE_HELP[s.mode] || "";
  $("hooks-line").textContent = st.hooks_ok ? "Input watch is on: moving the mouse or pressing a key hands control back to you." : "Input watch is OFF: takeover detection is unavailable.";
  seg("speed-seg", "speed", s.speed, (v) => saveSettings({ speed: v }));
  const num = (id, key) => { const el = $(id); if (document.activeElement !== el) el.value = s[key]; el.onchange = () => saveSettings({ [key]: Number(el.value) }); };
  num("max-turns", "max_turns"); num("max-seconds", "max_seconds"); num("cost-warn", "cost_warn_usd"); num("cost-cap", "cost_cap_usd"); num("image-edge", "image_edge");
  $("show-jarvis").checked = s.show_jarvis_to_model; $("show-jarvis").onchange = (e) => saveSettings({ show_jarvis_to_model: e.target.checked });
  $("fast-mode").checked = s.fast_mode; $("fast-mode").onchange = (e) => saveSettings({ fast_mode: e.target.checked });
  $("speak-replies").checked = s.speak_replies; $("speak-replies").onchange = (e) => saveSettings({ speak_replies: e.target.checked });
  $("voice-help").textContent = st.role_labels.tts ? `Spoken with ${st.role_labels.tts.model}.` : st.windows_voices?.length ? `Spoken with the Windows voice ${st.windows_voices[0]} on this PC.` : "Replies show as text.";
  const tog = (id, key) => { $(id).checked = !!s[key]; $(id).onchange = (e) => saveSettings({ [key]: e.target.checked }); };
  tog("ws-mode", "ws_mode"); tog("quick-endpoint", "quick_endpoint");
  tog("live-session", "live_session");
  $("live-session").disabled = !st.realtime_model;
  $("live-help").textContent = st.realtime_model ? `One open connection per task with ${st.realtime_model}: the screen streams in as it changes and actions stream out, instead of one request per step.` : "Needs an OpenAI key with a realtime model; none is available now.";
  tog("verify-done", "verify_done"); tog("risk-check", "risk_check"); tog("all-displays", "all_displays"); tog("local-only", "local_only");
  if (document.activeElement !== $("workspace")) $("workspace").value = s.workspace || "";
  $("workspace-save").onclick = async () => { await saveSettings({ workspace: $("workspace").value }); toast(s.workspace ? "Workspace saved" : "Files may change anywhere"); };
  if (document.activeElement !== $("update-url")) $("update-url").value = s.update_url || "";
  $("startup").checked = !!st.startup;
  $("startup").onchange = async (e) => { try { S.state = await api("/api/startup", "POST", { on: e.target.checked }); render(); } catch (err) { toast(err.message); } };
  $("install-help").textContent = st.installed ? "Installed for this user: Start menu, desktop icon, Settings > Apps." : "Running from where it was downloaded. Installing adds Start menu and desktop icons and an uninstall entry.";
  $("install-btn").hidden = !!st.installed;
  disclosureRender(); historyStateRender();
  const c = st.cost;
  $("cost-detail").textContent = `this session ${money(c.session_usd)} · ${c.calls} calls · ${c.input + c.cached} in · ${c.output} out`;
  $("paths").textContent = `${st.data_dir} · Jarvis ${st.version} · ${st.apps} apps indexed`;
  if (document.activeElement !== $("instructions")) $("instructions").value = s.custom_instructions;
  $("notes").innerHTML = st.notes.map((n) => `<li>${esc(n)}</li>`).join("");
  $("notes-empty").hidden = st.notes.length > 0; $("reset-row").hidden = st.notes.length === 0;
  const facts = [["acting with", st.role_labels.actor ? st.role_labels.actor.model : "no model"], ["hearing", st.role_labels.stt ? st.role_labels.stt.model : "no voice key"], ["user", st.user]];
  $("rail-facts").innerHTML = facts.map(([k, v]) => `<dt>${k}</dt><dd>${esc(v)}</dd>`).join("");
  $("meter").textContent = money(c.session_usd);
  $("mic").disabled = !st.role_labels.stt && !st.local_stt;
  $("mic").title = st.role_labels.stt ? `Speak a task · ${st.role_labels.stt.model}` : st.local_stt ? "Speak a task · Windows speech recognition on this PC" : "Add a speech key in Models";
}
$("save-instr").onclick = async () => { await saveSettings({ custom_instructions: $("instructions").value }); $("instr-saved").textContent = "saved " + new Date().toLocaleTimeString(); };
// Deleting memory says what goes before it goes.
$("reset-mem").onclick = () => {
  const st = S.state, n = st.notes.length + Object.values(st.app_notes || {}).reduce((a, v) => a + v.length, 0);
  $("reset-warn").textContent = `This deletes ${n} note${n === 1 ? "" : "s"} and ${st.history_count} task${st.history_count === 1 ? "" : "s"} of history. Routines and tools stay.`;
  for (const id of ["reset-warn", "reset-yes", "reset-no"]) $(id).hidden = false;
  $("reset-mem").hidden = true;
};
const resetDone = () => { for (const id of ["reset-warn", "reset-yes", "reset-no"]) $(id).hidden = true; $("reset-mem").hidden = false; };
$("reset-no").onclick = resetDone;
$("reset-yes").onclick = async () => { S.state = await api("/api/memory", "DELETE"); resetDone(); render(); historyLoad(); toast("Notes and history deleted"); };

// ---------- what leaves this PC ----------
function disclosureRender() {
  const st = S.state, s = st.settings, L = st.role_labels;
  const row = (title, sub, on) => `<div class="row"><div><b>${esc(title)}</b><span>${esc(sub)}</span></div><span class="pill-flag${on ? " on" : ""}">${on ? "sent" : "stays here"}</span></div>`;
  const who = (l) => l ? `${l.provider_name} (${l.model})` : null;
  $("disclosure").innerHTML =
    row("Screenshots, the names of on-screen controls, your task's words", who(L.actor) ? `to ${who(L.actor)} on every step${L.fallback ? `; to ${who(L.fallback)} if the first fails` : ""}` : "no acting model", !!L.actor && !L.actor.provider.match(/ollama|lmstudio/)) +
    row("A smaller screenshot and the task summary", L.router ? `to ${who(L.router)} when it double-checks done or rates a risky step` : "no checker model", !!L.router && (s.verify_done || s.risk_check)) +
    row("Your voice (only while you speak)", L.stt ? `to ${who(L.stt)}` : st.local_stt ? "transcribed by Windows on this PC" : "no speech model", !!L.stt) +
    row("Spoken replies' text", L.tts ? `to ${who(L.tts)}` : "spoken by a Windows voice on this PC", !!L.tts) +
    row("Text of files, the clipboard or the computer's sound that Jarvis reads", "only to the acting model, only when a task asks for it; secret-looking files only if setup allowed", !!L.actor) +
    row("Logs, history, notes, keys", `kept in ${st.data_dir}; keys encrypted for this Windows user; nothing is sent anywhere else`, false);
}

// ---------- history, routines, queue ----------
async function historyLoad() {
  try {
    const v = await api("/api/history?q=" + encodeURIComponent($("hist-q").value || ""));
    const list = v.history || [];
    $("history-empty").hidden = list.length > 0;
    $("history").innerHTML = "";
    for (const e of list) {
      const li = document.createElement("li"); li.className = "h " + (e.status === "done" ? "ok" : "bad");
      const when = new Date(e.ts).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
      li.innerHTML = `<details><summary><span class="t"></span><span class="m mono"></span></summary><p class="s"></p><ol class="steps-h"></ol><div class="row-end save"></div></details>`;
      li.querySelector(".t").textContent = e.text;
      li.querySelector(".m").textContent = `${when} · ${e.status} · ${e.seconds.toFixed(1)} s · ${money(e.usd)}`;
      li.querySelector(".s").textContent = e.summary;
      li.querySelector(".steps-h").innerHTML = e.steps.map((x) => `<li>${esc(x)}</li>`).join("");
      if (e.recipe?.length) {
        const box = li.querySelector(".save");
        box.innerHTML = `<input type="text" placeholder="routine name" aria-label="Routine name" maxlength="60"><button class="btn">Save as routine</button>`;
        box.querySelector("button").onclick = async () => {
          const name = box.querySelector("input").value.trim() || e.text.slice(0, 40);
          try { await api("/api/routines", "POST", { from: e.id, name }); toast(`Routine "${name}" saved: say or type its name`); } catch (err) { toast(err.message); }
        };
      }
      $("history").appendChild(li);
    }
  } catch (err) { toast(err.message); }
}
$("hist-q").addEventListener("input", () => { clearTimeout(historyLoad.h); historyLoad.h = setTimeout(historyLoad, 250); });
function historyStateRender() {
  const st = S.state;
  const r = st.routines || [];
  $("routines-empty").hidden = r.length > 0;
  $("routines").innerHTML = "";
  for (const x of r) {
    const li = document.createElement("li");
    li.innerHTML = `<span><b></b><span class="mono"></span></span><span><button class="btn primary">Run</button> <button class="btn">Delete</button></span>`;
    li.querySelector("b").textContent = x.name;
    li.querySelector(".mono").textContent = ` ${x.steps.length} steps · run ${x.runs} time${x.runs === 1 ? "" : "s"}`;
    const [run, del] = li.querySelectorAll("button");
    run.onclick = () => api("/api/routines/run", "POST", { name: x.name }).catch((e) => toast(e.message));
    del.onclick = () => api("/api/routines", "DELETE", { name: x.name }).catch((e) => toast(e.message));
    $("routines").appendChild(li);
  }
  queueRender(st.queue || []);
  const an = Object.entries(st.app_notes || {});
  $("app-notes-empty").hidden = an.length > 0;
  $("app-notes").innerHTML = an.map(([app, notes]) => `<div class="app-note"><h4>${esc(app)} <button class="text-btn" data-app="${esc(app)}">Delete</button></h4><ol class="notes">${notes.map((n) => `<li>${esc(n)}</li>`).join("")}</ol></div>`).join("");
  for (const b of $("app-notes").querySelectorAll("button")) b.onclick = () => api("/api/app-notes", "DELETE", { name: b.dataset.app }).catch(() => {});
  const tools = st.tools || [];
  $("tools-empty").hidden = tools.length > 0;
  $("tools").innerHTML = tools.map((t) => `<li><b>${esc(t.name)}</b> <span class="mono">${esc(t.lang)}</span> ${esc(t.description)} <button class="text-btn" data-tool="${esc(t.name)}">Delete</button></li>`).join("");
  for (const b of $("tools").querySelectorAll("button")) b.onclick = () => api("/api/tools", "DELETE", { name: b.dataset.tool }).catch(() => {});
  const it = st.interrupted;
  $("resume").hidden = !it || !!S.run;
  if (it) $("resume-text").textContent = `Jarvis closed during "${(it.text || "").slice(0, 70)}".`;
  requestAnimationFrame(syncPill);
}
function queueRender(q) {
  $("queue-box").hidden = q.length === 0;
  $("queue-list").innerHTML = q.map((t) => `<li>${esc(t)}</li>`).join("");
  if (S.run && q.length) $("strip-meta").dataset.queue = `${q.length} queued`;
}
$("queue-clear").onclick = () => api("/api/queue", "DELETE").catch(() => {});
$("resume-go").onclick = () => api("/api/resume", "POST").catch((e) => toast(e.message));
$("resume-no").onclick = () => api("/api/resume", "DELETE").catch(() => {});

// ---------- install and updates ----------
async function installNow(restart = true, desktop = true) {
  const r = await api("/api/install", "POST", { desktop, restart });
  if (restart) toast(r.restarting ? "Installed. Jarvis restarts from its new place…" : "Installed: " + r.check, 6000);
  return r;
}
$("install-btn").onclick = () => installNow().catch((e) => toast(e.message, 6000));
$("update-check").onclick = async () => {
  try {
    await saveSettings({ update_url: $("update-url").value });
    const v = await api("/api/update");
    $("update-help").textContent = v.available ? `Jarvis ${v.latest} is available${v.verified ? "" : " (no published SHA-256, so it will not be installed)"}.` : `Jarvis ${v.current} is the latest.`;
    $("update-apply").hidden = !(v.available && v.verified);
  } catch (e) { $("update-help").textContent = "Could not check: " + e.message; }
};
$("update-apply").onclick = async () => {
  try { const v = await api("/api/update", "POST"); toast(v.updated ? `Updated to ${v.updated}. Quit and start Jarvis to use it.` : "Already up to date.", 7000); }
  catch (e) { toast(e.message, 7000); }
};
$("revoke").onclick = async () => { S.state = await api("/api/setup", "DELETE"); render(); };

// ---------- one-time setup ----------
const KEY_PREFIX = [["sk-ant-", "anthropic"], ["sk-or-", "openrouter"], ["gsk_", "groq"], ["xai-", "xai"], ["AIza", "gemini"], ["sk-", "openai"]];
const SETUP_LAST = 5;
// Install is done during setup (the first step) or skipped; Finish then restarts from the installed copy.
S.installedNow = false;
function setupRender() {
  const st = S.state;
  $("setup").hidden = !!st.setup;
  if (st.setup) return;
  if (S.view !== "console") { setView("console"); toHost("expand"); }
  $("setup-user").textContent = `Windows user ${st.user}`;
  if (st.installed && S.step === 1 && !S.installedNow) S.step = 2;
  setupStep(S.step);
  // Keys Jarvis found (pasted here, or set in Windows' environment) and what each can do.
  // Once a working key fills the roles, keys that are refused (no credit, revoked) are not shown
  // here; the Models tab still lists them.
  const working = !!st.role_labels?.actor;
  const found = S.models.filter((p) => p.configured && !p.local && !(working && (p.blocked || !p.ok)));
  const rows = found.map((p) => {
    const bad = !p.ok || p.blocked;
    const from = p.key_source === "environment" ? " (key found in Windows' environment)" : "";
    const what = p.blocked ? "this key is refused: " + p.blocked.replace(/[.\s]+$/, "").slice(0, 90) + ". Add credit there, or paste another key."
      : p.ok ? `works: ${p.models.length} models, ${p.models.filter(FIT.actor).length} can see the screen` : p.error ? "not accepted: " + p.error : "checking…";
    return `<div class="f${bad ? " bad" : ""}"><span>${esc(p.name + from)}</span><span>${esc(what)}</span></div>`;
  });
  if (!found.length) rows.push(`<div class="f"><span>No key yet</span><span>Paste one above. OpenAI keys start with sk-, Anthropic with sk-ant-, Gemini with AIza.</span></div>`);
  $("setup-found").innerHTML = rows.join("");
  rolesRender("setup-roles");
}
function setupStep(n) {
  S.step = n;
  for (const el of document.querySelectorAll(".sstep")) el.hidden = Number(el.dataset.step) !== n;
  for (const li of $("steplist").children) li.dataset.on = Number(li.dataset.step) < n ? "done" : Number(li.dataset.step) === n ? "now" : "";
  $("setup-back").hidden = n === 1 || (n === 2 && S.state?.installed && !S.installedNow);
  $("setup-next").hidden = n === 1;
  $("setup-next").textContent = n === SETUP_LAST ? "Grant and start" : "Next";
  const hasActor = !!S.state?.role_labels?.actor;
  $("setup-hint").textContent = n === 4 && !hasActor ? "Add a key whose provider has a model that can see the screen" : "";
  $("setup-next").disabled = n === 4 && !hasActor;
}
$("install-now").onclick = async () => {
  const b = $("install-now"); b.disabled = true; b.textContent = "Installing…";
  try {
    const r = await installNow(false, $("p-desktop").checked);
    if ($("p-startup").checked) await api("/api/startup", "POST", { on: true }).catch(() => {});
    S.installedNow = true;
    $("install-checks").hidden = false;
    $("install-checks").innerHTML = r.check.split(", ").map((c) => `<li>${esc(c)}</li>`).join("");
    $("install-lede").textContent = `Installed in ${r.installed}.`;
    b.textContent = "Installed";
    setTimeout(() => setupStep(2), 900);
  } catch (e) { toast("Install failed: " + e.message, 7000); b.disabled = false; b.textContent = "Install"; }
};
$("install-skip").onclick = () => setupStep(2);
$("setup-back").onclick = () => setupStep(Math.max(1, S.step - 1));
$("setup-next").onclick = async () => {
  if (S.step < SETUP_LAST) return setupStep(S.step + 1);
  const b = $("setup-next"); b.disabled = true;
  try {
    await api("/api/settings", "POST", { speak_replies: $("p-speak").checked }).catch(() => {});
    S.state = await api("/api/setup", "POST", { allow_consequential: $("p-cons").checked, allow_commands: $("p-cmd").checked, send_sensitive_windows: $("p-secret").checked });
    render(); setView("pill"); toHost("compact");
    // Installed during setup: carry on from the installed copy, so the tray and start-up use it.
    if (S.installedNow && !S.state.installed) { await installNow(true, $("p-desktop").checked); return; }
    toast("Ready. Press Ctrl+Shift+Space from any app.");
  } catch (e) { toast(e.message); b.disabled = false; }
};
$("setup-key-add").onclick = async () => {
  const input = $("setup-key"), key = input.value.trim(), b = $("setup-key-add");
  if (!key) return input.focus();
  const provider = $("setup-provider").value || (KEY_PREFIX.find(([p]) => key.startsWith(p)) || [])[1];
  if (!provider) { toast("Jarvis cannot tell which company this key is from. Pick the provider in the list, then press Add key.", 6500); $("setup-provider").focus(); return; }
  b.disabled = true; b.textContent = "Checking";
  try { await api("/api/keys", "POST", { provider, key }); input.value = ""; await load(); toast("Key accepted"); }
  catch (e) { toast(e.message, 6500); }
  finally { b.disabled = false; b.textContent = "Add key"; }
};
$("setup-key").addEventListener("keydown", (e) => { if (e.key === "Enter") $("setup-key-add").click(); });
$("mic-check").onclick = async () => {
  try { const s = await navigator.mediaDevices.getUserMedia({ audio: true }); s.getTracks().forEach((t) => t.stop()); $("mic-check-text").textContent = "Allowed."; $("mic-check").disabled = true; }
  catch (e) { $("mic-check-text").textContent = "Not allowed: " + e.message; }
};

// ---------- tabs ----------
function showTab(name) {
  for (const t of document.querySelectorAll(".tab")) t.setAttribute("aria-current", t.dataset.tab === name ? "page" : "false");
  for (const p of document.querySelectorAll(".panel")) p.hidden = p.dataset.panel !== name;
  if (name === "live") requestAnimationFrame(marks);
  if (name === "history") historyLoad();
}
for (const t of document.querySelectorAll(".tab")) t.onclick = () => showTab(t.dataset.tab);

// ---------- wiring ----------
function render() {
  if (!S.state) return;
  setupRender(); rolesRender(); providersRender(); settingsRender();
  if (!S.run && !S.rec) idleStatus();
}
async function load() { const v = await api("/api/state"); S.state = v.state; S.models = v.models; render(); }

function connect() {
  const ws = new WebSocket(`ws://${location.host}/ws?t=${TOKEN}`);
  ws.binaryType = "arraybuffer";
  S.ws = ws;
  ws.onmessage = (m) => {
    const { type, data } = JSON.parse(m.data);
    switch (type) {
      case "hello": S.state = data.state; S.models = data.models; render(); if (data.state.running) { S.run = data.state.running; $("stop").hidden = false; } break;
      case "state": S.state = data; render(); break;
      case "models": S.models = data; render(); break;
      case "run_start": onRunStart(data); break;
      case "frame": drawFrame(data); break;
      case "thinking": status("thinking", "thinking"); if (S.run) stripNow(`Thinking with ${data.model}…`); break;
      case "line": onLine(data); break;
      case "turn_end": if (data.first_token_ms != null) $("st-ttft").textContent = data.first_token_ms + " ms"; break;
      case "run_end": onRunEnd(data); if (!$("console").hidden) historyLoad(); break;
      case "say": { const li = document.createElement("li"); li.className = "said"; li.textContent = data.text; feedAdd(li); S.said = true; stripNow(data.text, "said"); stripShow(true); speak(data.text); if (S.view === "console") toast(data.text, 6000); break; }
      case "cost": $("meter").textContent = money(data.cost.session_usd); $("st-tok").textContent = `${data.last.input + data.last.cached} in · ${data.last.output} out`; if (S.state) S.state.cost = data.cost; break;
      case "takeover": if (S.run) { status("paused", "you have control"); stripNow("Paused: you have control. Jarvis carries on when you stop.", "running"); } break;
      case "paused": status("paused", "you have control"); break;
      case "resumed": status("working", "working"); if (S.run) stripNow("Carrying on…"); break;
      case "steer": toast("Added: " + data.text); break;
      case "queue": if (S.state) S.state.queue = data.queue; queueRender(data.queue); break;
      case "helper": { const li = document.createElement("li"); li.className = "said"; li.textContent = `Helper: ${data.answer}`; feedAdd(li); break; }
      case "transcript": {
        const a = $("ask");
        if (data.partial != null) { a.value = data.partial; a.classList.add("heard"); }
        if (data.final != null) { a.value = data.final; a.classList.add("heard"); clearTimeout(S.clearAsk); S.clearAsk = setTimeout(() => { if (a.classList.contains("heard")) { a.value = ""; a.classList.remove("heard"); } }, 1600); }
        break;
      }
      case "listening":
        if (data.on === false && S.rec?.live) { stopMic(); toast("Stopped listening. Press the microphone or Ctrl+D to talk again."); }
        else if (data.speaking === true) status("listening", "hearing you");
        else if (data.speaking === false) status("thinking", "got it");
        break;
      case "notice": toast(data.text, 5200); break;
    }
  };
  ws.onclose = () => { status("error", "reconnecting"); setTimeout(connect, 800); };
}

const Q = new URLSearchParams(location.search);
setView(Q.get("view") === "console" ? "console" : "pill");
showTab(["live", "history", "models", "safety", "memory", "settings"].includes(Q.get("tab")) ? Q.get("tab") : "live");
connect();
})();
