// All DOM work lives here. Nothing in this file knows about sockets or audio.
const $ = (id) => document.getElementById(id);

const LABELS = {
  idle: "Standing by",
  connecting: "Connecting",
  listening: "Listening",
  speaking: "Speaking",
  working: "Working",
  stopped: "Stopped",
};
const TONES = { speaking: "gold", working: "gold", stopped: "red" };

function el(tag, cls, text) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text !== undefined) node.textContent = text;
  return node;
}

let lastNote = null; // { el, text, count } so identical consecutive lines collapse into one with a count
let sessionActive = false;

const CAP_HINTS = {
  code: "Running code is off. Start Docker Desktop, then restart Jarvis.",
  windows: "Typing and clicking in apps is off. Start Jarvis with .\\start.ps1 (without -NoWindowsUi) to turn it on.",
};
const POLICY_KEYS = ["allow_consequential", "allow_commands", "allow_code", "allow_screen"];
const MODEL_ROLES = { voice: "model-voice", backend: "model-backend", code: "model-code" };

// Keep the newest line visible by scrolling the log itself. scrollIntoView would also scroll the page.
const stickToBottom = () => { const log = $("log"); log.scrollTop = log.scrollHeight; };

export const ui = {
  // ---- one-time setup -------------------------------------------------------------------------------
  /** Shows the setup dialog. `cancellable` is false on first run: there is nothing to go back to. */
  showSetup(policy, cancellable) {
    const form = $("setup-form");
    for (const key of POLICY_KEYS) if (policy && key in policy && (cancellable || Object.values(policy).some(Boolean))) form.elements[key].checked = Boolean(policy[key]);
    $("setup-cancel").hidden = !cancellable;
    $("setup").hidden = false;
    form.elements[POLICY_KEYS[0]].focus();
  },
  hideSetup() { $("setup").hidden = true; },
  isSetupOpen: () => !$("setup").hidden,
  onSetupSave(fn) {
    $("setup-form").onsubmit = (e) => {
      e.preventDefault();
      const form = $("setup-form");
      fn(Object.fromEntries(POLICY_KEYS.map((k) => [k, form.elements[k].checked])));
    };
  },
  onSetupCancel: (fn) => ($("setup-cancel").onclick = fn),
  onRerunSetup: (fn) => ($("rerun-setup").onclick = fn),

  /** Shows the saved policy as chips. */
  showPolicy(policy) {
    for (const key of POLICY_KEYS) {
      const chip = document.querySelector(`#policy-chips [data-policy="${key}"]`);
      if (chip) chip.dataset.on = policy?.[key] ? "yes" : "no";
    }
  },

  // ---- models ---------------------------------------------------------------------------------------
  /** Fills the three dropdowns with what the providers returned live; nothing is hard-coded. */
  showModels(state) {
    for (const [role, id] of Object.entries(MODEL_ROLES)) {
      const sel = $(id), info = state.models?.[role] ?? { options: [], selected: "" };
      sel.textContent = "";
      if (!info.options.length) sel.append(el("option", "", "No models returned"));
      for (const name of info.options) {
        const o = el("option", "", name);
        o.value = name;
        sel.append(o);
      }
      sel.value = info.selected;
      sel.disabled = sessionActive || !info.options.length;
    }
    const parts = Object.entries(state.providers ?? {}).map(([name, p]) =>
      p.ok ? `${name}: ${p.count} models` : `${name}: ${p.error}`);
    const transport = state.models?.voice?.transport;
    $("provider-status").textContent = parts.join(" · ") + (transport ? ` · voice via ${transport === "live" ? "live session" : "Realtime API"}` : "");
    const problems = $("model-problems");
    problems.hidden = !state.problems?.length;
    problems.textContent = (state.problems ?? []).join(" ");
  },
  modelChoice: () => Object.fromEntries(Object.entries(MODEL_ROLES).map(([role, id]) => [role, $(id).value])),
  onModelChange: (fn) => Object.values(MODEL_ROLES).forEach((id) => ($(id).onchange = (e) => fn(e.target.id, e.target.value))),
  onRefreshModels: (fn) => ($("refresh-models").onclick = fn),

  // ---- session --------------------------------------------------------------------------------------
  onStart: (fn) => ($("start").onclick = fn),
  onEnd: (fn) => ($("end").onclick = fn),
  onKill: (fn) => ($("kill").onclick = fn),

  setState(state, detail = "") {
    $("state-label").textContent = LABELS[state] ?? state;
    $("state-label").dataset.tone = TONES[state] ?? "";
    $("state-detail").textContent = detail;
  },

  setSession(active) {
    sessionActive = active;
    $("start").hidden = active;
    $("end").hidden = !active;
    Object.values(MODEL_ROLES).forEach((id) => { if ($(id).options.length && $(id).options[0].value) $(id).disabled = active; });
    $("refresh-models").disabled = active;
    if (!active) $("start").disabled = false;
  },
  setBusy: (busy) => ($("start").disabled = busy),

  /** Shows what Jarvis can do right now. */
  setCapability(name, on) {
    const item = document.querySelector(`#caps [data-cap="${name}"]`);
    if (item) item.dataset.on = on ? "yes" : "no";
    const hint = $({ code: "sandbox-status", windows: "windows-ui-status" }[name] ?? "");
    if (hint) {
      hint.hidden = on;
      hint.textContent = on ? "" : CAP_HINTS[name];
    }
  },
  setSandbox: (available) => ui.setCapability("code", available),
  setWindowsUi: (available) => ui.setCapability("windows", available),

  onClear: (fn) => ($("clear-log").onclick = fn),
  clearLog() {
    $("log").textContent = "";
    $("empty").hidden = false;
    lastNote = null;
  },

  lockAfterKill() {
    $("start").disabled = true;
    $("end").hidden = true;
    $("kill").disabled = true;
    $("rerun-setup").disabled = true;
    ui.setState("stopped", "Everything was stopped. Start Jarvis again to continue.");
  },

  /** Call after text is appended to an existing message. */
  scrollLog: stickToBottom,

  addMessage(role) {
    $("empty").hidden = true;
    lastNote = null;
    const wrap = el("div", `msg ${role}`);
    wrap.append(el("b", "", role === "user" ? "You" : "Jarvis"));
    const text = el("span", "text");
    wrap.append(text);
    $("log").append(wrap);
    stickToBottom();
    return text;
  },

  note(text, kind = "") {
    $("empty").hidden = true;
    if (lastNote && lastNote.text === text && lastNote.kind === kind && $("log").lastElementChild === lastNote.el) {
      lastNote.count += 1;
      lastNote.el.textContent = `${text} ×${lastNote.count}`;
      return;
    }
    const p = el("p", `note ${kind}`.trim(), text);
    $("log").append(p);
    lastNote = { el: p, text, kind, count: 1 };
    stickToBottom();
  },
};
