// The "History & privacy" dialog: history, routines, notes and tools, the reset warning, and the
// "What leaves this PC" disclosure. DOM only; it asks the gateway through the callbacks it is given.
const $ = (id) => document.getElementById(id);

function el(tag, cls, text) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text !== undefined) node.textContent = text;
  return node;
}

const TABS = ["history", "routines", "notes", "privacy"];
const pill = (on) => el("span", `pill-flag${on ? " on" : ""}`, on ? "sent" : "stays here");

/** Rows of "What leaves this PC", from the state the AI service sent (the models actually chosen). */
export function disclosureRows(state) {
  const m = state.models ?? {}, o = state.options ?? {}, sel = (r) => m[r]?.selected || "";
  const keys = Object.entries(state.keys ?? {}).filter(([, v]) => v).map(([k]) => k);
  const voice = sel("voice"), agent = sel("backend"), code = sel("code"), checker = sel("checker");
  const via = m.voice?.transport === "live" ? "live-session API" : "Realtime API";
  return [
    { title: "Your voice, while a session is open", sub: voice ? `to OpenAI (${voice}, ${via}); the spoken reply comes back the same way` : "no voice model", on: !!voice },
    { title: "What you type, and what tools read for the model",
      sub: agent ? `to OpenAI (${voice || "the voice model"}, or ${agent} for typed requests and delegated work): your words, window titles, screen text, file text and clipboard text that a request needs` : "no agent model", on: !!agent },
    { title: "Code the coder agent writes, and its output", sub: code ? `to OpenAI (${code}); it runs only in the local sandbox` : "no code model", on: !!code },
    { title: "Risky steps, for the checker",
      sub: checker && o.risk_check ? `to OpenAI (${checker}): your request's words and a one-line description of the step, including text about to be typed` : o.risk_check ? "no checker model" : "risk checks are off", on: !!checker && !!o.risk_check },
    { title: "Model lists", sub: keys.length ? `your key is sent to ${keys.join(", ")} only to ask which models it can use` : "no provider keys set", on: keys.length > 0 },
    { title: "Screen text recognition", sub: "Windows' own OCR runs on this PC; the picture is a temp file deleted right after", on: false },
    { title: "History, routines, notes, saved tools, logs", sub: `kept in ${state.data_dir ?? "the state folder"} and the repo-root log files; never sent anywhere; anything shaped like an API key is cut out`, on: false },
  ];
}

export function initMemory({ gateway, toast, onRun }) {
  let state = null, entries = [], resetCounts = null;
  const open = () => { $("memory").hidden = false; gateway().history($("history-q").value); select("history"); $("tab-history").focus(); };
  const close = () => { $("memory").hidden = true; $("open-memory").focus(); };

  function select(name) {
    for (const t of TABS) {
      $(`tab-${t}`).setAttribute("aria-selected", String(t === name));
      $(`pane-${t}`).hidden = t !== name;
    }
  }
  TABS.forEach((t) => ($(`tab-${t}`).onclick = () => select(t)));
  $("tablist").addEventListener("keydown", (e) => {   // arrow keys move between the tabs
    const i = TABS.findIndex((t) => $(`tab-${t}`).getAttribute("aria-selected") === "true");
    const next = e.key === "ArrowRight" ? (i + 1) % TABS.length : e.key === "ArrowLeft" ? (i + TABS.length - 1) % TABS.length : -1;
    if (next >= 0) { e.preventDefault(); select(TABS[next]); $(`tab-${TABS[next]}`).focus(); }
  });
  $("open-memory").onclick = open;
  $("memory-close").onclick = close;
  $("memory").addEventListener("keydown", (e) => { if (e.key === "Escape") close(); });
  let timer;
  $("history-q").oninput = () => { clearTimeout(timer); timer = setTimeout(() => gateway().history($("history-q").value), 250); };

  function renderHistory() {
    const list = $("history-list");
    list.textContent = "";
    $("history-empty").hidden = entries.length > 0;
    for (const e of entries) {
      const li = el("li", `entry ${e.status === "done" ? "ok" : "bad"}`);
      const d = el("details");
      const sum = el("summary");
      sum.append(el("span", "entry-text", e.text));
      const when = new Date(e.ts).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
      sum.append(el("span", "entry-meta", `${when} · ${e.status} · ${Number(e.seconds || 0).toFixed(1)} s · ${e.source}`));
      d.append(sum);
      if (e.summary) d.append(el("p", "entry-summary", e.summary));
      const steps = el("ol", "small-list");
      for (const s of e.steps ?? []) steps.append(el("li", "", s));
      d.append(steps);
      if (e.recipe?.length) {
        const row = el("div", "save-row");
        const input = el("input"); input.type = "text"; input.maxLength = 60; input.placeholder = "Routine name"; input.setAttribute("aria-label", "Routine name");
        const btn = el("button", "btn small", "Save as routine"); btn.type = "button";
        btn.onclick = () => gateway().routineSave(e.id, input.value.trim() || e.text.slice(0, 40));
        row.append(input, btn);
        d.append(row);
      } else if (e.status === "done") {
        d.append(el("p", "hint", "Not saved as a routine: this request used a step that cannot be repeated without the model."));
      }
      li.append(d);
      list.append(li);
    }
  }

  function renderRoutines() {
    const items = state?.memory?.routines ?? [];
    const list = $("routine-list");
    list.textContent = "";
    $("routines-empty").hidden = items.length > 0;
    for (const r of items) {
      const li = el("li", "entry");
      const head = el("div", "routine-row");
      const label = el("span", "entry-text", r.name);
      const meta = el("span", "entry-meta", `${r.steps} step${r.steps === 1 ? "" : "s"} · run ${r.runs} time${r.runs === 1 ? "" : "s"}`);
      const run = el("button", "btn small", "Run"); run.type = "button";
      run.onclick = () => { gateway().routineRun(r.name, !!state?.work?.running); onRun?.(); };
      const del = el("button", "btn small danger", "Delete"); del.type = "button";
      del.setAttribute("aria-label", `Delete routine ${r.name}`);
      del.onclick = () => gateway().routineDelete(r.name);
      head.append(label, meta, run, del);
      li.append(head);
      if (r.task) li.append(el("p", "hint", `From: ${r.task}`));
      list.append(li);
    }
  }

  function renderNotes() {
    const notes = Object.entries(state?.memory?.app_notes ?? {});
    const box = $("notes-list");
    box.textContent = "";
    $("notes-empty").hidden = notes.length > 0;
    for (const [app, items] of notes) {
      const wrap = el("div", "app-note");
      const h = el("h4", "", app);
      const del = el("button", "linkish", "Delete"); del.type = "button";
      del.setAttribute("aria-label", `Delete the notes for ${app}`);
      del.onclick = () => gateway().notesDelete(app);
      h.append(" ", del);
      const ol = el("ol", "small-list");
      for (const n of items) ol.append(el("li", "", n));
      wrap.append(h, ol);
      box.append(wrap);
    }
    const tools = state?.memory?.tools ?? [];
    const tl = $("tools-list");
    tl.textContent = "";
    $("tools-empty").hidden = tools.length > 0;
    for (const t of tools) {
      const li = el("li", "");
      li.append(el("b", "", t.name), ` ${t.description} `);
      const del = el("button", "linkish", "Delete"); del.type = "button";
      del.setAttribute("aria-label", `Delete the tool ${t.name}`);
      del.onclick = () => gateway().toolDelete(t.name);
      li.append(del);
      tl.append(li);
    }
    const c = state?.memory?.counts;
    $("reset-row").hidden = !c || (c.history + c.app_notes === 0);
  }

  // Deleting says what goes before it goes, and only deletes what the warning counted.
  $("reset-mem").onclick = () => {
    const c = state.memory.counts;
    resetCounts = { history: c.history, app_notes: c.app_notes };
    const n = (v, one, many) => `${v} ${v === 1 ? one : many}`;
    $("reset-warn").textContent = `This deletes ${n(c.app_notes, "program note", "program notes")} and ${n(c.history, "request", "requests")} of history. Routines and saved tools stay.`;
    for (const id of ["reset-warn", "reset-yes", "reset-no"]) $(id).hidden = false;
    $("reset-mem").hidden = true;
    $("reset-no").focus();
  };
  const resetDone = () => { for (const id of ["reset-warn", "reset-yes", "reset-no"]) $(id).hidden = true; $("reset-mem").hidden = false; resetCounts = null; };
  $("reset-no").onclick = () => { resetDone(); $("reset-mem").focus(); };
  $("reset-yes").onclick = () => { gateway().memoryReset(resetCounts); resetDone(); };

  function renderDisclosure() {
    const sheet = $("disclosure");
    sheet.textContent = "";
    for (const r of disclosureRows(state)) {
      const row = el("div", "row");
      const left = el("div");
      left.append(el("b", "", r.title), el("span", "", r.sub));
      row.append(left, pill(r.on));
      sheet.append(row);
    }
  }

  return {
    state(s) { state = s; renderRoutines(); renderNotes(); renderDisclosure(); },
    history(msg) { entries = msg.entries ?? []; renderHistory(); },
    refreshHistory() { if (!$("memory").hidden) gateway().history($("history-q").value); },
    // Answers to reset: the numbers moved since the warning, so show the new ones.
    resetResult(msg) { if (msg.ok) toast(`Deleted ${msg.deleted.app_notes} program note(s) and ${msg.deleted.history} request(s) of history`, "done"); else toast(msg.error, "warn"); },
    isOpen: () => !$("memory").hidden,
  };
}
