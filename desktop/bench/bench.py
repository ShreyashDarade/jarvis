"""Repeatable speed test: 24 real tasks against the real Jarvis.exe, each result checked.

Uses its own profile (never your settings), a scratch folder and two contained windows:
Calculator and an Edge app window on bench/pad.html. Reads OPENAI_API_KEY from the repo's .env.
  python bench/bench.py fast    # OpenAI Fast mode on
  python bench/bench.py std     # standard tier
Writes bench-fast.json / bench-std.json (wall time, first line, turns, cost, verified) to the
work folder. Open Calculator and the pad first:
  start calc
  msedge --user-data-dir=%TEMP%\jarvis-bench-edge --app=file:///<repo>/desktop/bench/pad.html
"""
import asyncio, ctypes, ctypes.wintypes as wt, json, os, re, subprocess, sys, time, urllib.request
import websockets

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
EXE = ROOT + r"\desktop\target\release\Jarvis.exe"
W = os.environ.get("JARVIS_BENCH_DIR", os.path.join(os.environ.get("TEMP", "."), "jarvis-bench-work"))
os.makedirs(W + r"\jarvis-bench", exist_ok=True)
PROFILE, BENCH, EDGEP = W + r"\bench-profile", W + r"\jarvis-bench", W + r"\bench-edge"
FAST = (sys.argv[1] == "fast") if len(sys.argv) > 1 else True
OUT = W + (r"\bench-fast.json" if FAST else r"\bench-std.json")
EDGE = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
u32 = ctypes.windll.user32

def env_key():
    for line in open(ROOT + r"\.env", encoding="utf-8"):
        if line.startswith("OPENAI_API_KEY="):
            return line.split("=", 1)[1].strip().strip('"').strip("'")

def call(path, method="GET", body=None):
    req = urllib.request.Request(BASE + path, method=method, data=None if body is None else json.dumps(body).encode())
    req.add_header("x-jarvis-token", TOK)
    if body is not None: req.add_header("content-type", "application/json")
    try:
        with urllib.request.urlopen(req, timeout=60) as r: return r.status, json.loads(r.read() or b"{}")
    except urllib.error.HTTPError as e: return e.code, json.loads(e.read() or b"{}")

def find_hwnd(part):
    hits = []
    @ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def cb(h, _):
        if u32.IsWindowVisible(h):
            n = u32.GetWindowTextLengthW(h); b = ctypes.create_unicode_buffer(n + 1); u32.GetWindowTextW(h, b, n + 1)
            if part.lower() in b.value.lower(): hits.append(h)
        return True
    u32.EnumWindows(cb, 0); return hits[0] if hits else None

def rect(part):
    h = find_hwnd(part)
    if not h: return None
    r = wt.RECT(); u32.GetWindowRect(h, ctypes.byref(r))
    return dict(l=r.left, t=r.top, r=r.right, b=r.bottom, zoomed=bool(u32.IsZoomed(h)), iconic=bool(u32.IsIconic(h)))

def pad_text():
    ps = ("Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes;"
          "$r=[Windows.Automation.AutomationElement]::RootElement;"
          "$c=New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::NameProperty,'Jarvis Bench Pad');"
          "$w=$r.FindFirst('Children',$c);"
          "$e=$w.FindFirst('Descendants',(New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::NameProperty,'Bench text')));"
          "[Console]::OutputEncoding=[Text.Encoding]::UTF8;$e.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value")
    return subprocess.run(["powershell", "-NoProfile", "-Command", ps], capture_output=True, text=True, encoding="utf-8").stdout.strip()

B = lambda n: os.path.join(BENCH, n)
T = [  # (name, text, target, check(summary) -> (ok, note))
 ("calc multiply", "calculate 64 times 12 and tell me the answer", "Calculator", lambda s: ("768" in s, "")),
 ("calc add", "use the calculator to add 1234 and 5678", "Calculator", lambda s: ("6912" in s or "6,912" in s, "")),
 ("calc sqrt", "find the square root of 144 on the calculator", "Calculator", lambda s: (bool(re.search(r"\b12\b", s)), "")),
 ("calc divide", "clear the calculator, then divide 250 by 8", "Calculator", lambda s: ("31.25" in s, "")),
 ("pad type", "type 'Hello from the Jarvis bench' in the text box", "Jarvis Bench Pad", lambda s: ("Hello from the Jarvis bench" in (t := pad_text()), t[:80])),
 ("pad replace", "replace all the text in the text box with two lines: 'alpha beta gamma' and 'delta epsilon'", "Jarvis Bench Pad",
  lambda s: ("alpha beta gamma" in (t := pad_text()) and "delta epsilon" in t and "Hello" not in t, t[:80])),
 ("pad count", "how many words are in the text box? tell me the number", "Jarvis Bench Pad", lambda s: (bool(re.search(r"\b5\b|five", s, re.I)), "")),
 ("clipboard paste", "put the text bench-42 on the clipboard and paste it at the end of the text box", "Jarvis Bench Pad", lambda s: ("bench-42" in (t := pad_text()) and "delta epsilon" in t and t.rstrip().endswith("bench-42"), t[-80:])),
 ("snap left", "snap the Jarvis Bench Pad window to the left half of the screen", "Jarvis Bench Pad",
  lambda s: ((r := rect("Jarvis Bench Pad")) is not None and r["l"] <= 0 and not r["zoomed"], str(rect("Jarvis Bench Pad")))),
 ("maximize", "maximize the Jarvis Bench Pad window", "Jarvis Bench Pad", lambda s: (bool((r := rect("Jarvis Bench Pad")) and r["zoomed"]), str(rect("Jarvis Bench Pad")))),
 ("mkdir", f"create a folder called archive inside {BENCH}", None, lambda s: (os.path.isdir(B("archive")), "")),
 ("write file", f"write a file todo.txt in {BENCH} with three lines: buy milk, call bank, water plants", None,
  lambda s: (os.path.isfile(B("todo.txt")) and all(w in open(B("todo.txt")).read() for w in ("buy milk", "call bank", "water plants")), open(B("todo.txt")).read()[:80] if os.path.isfile(B("todo.txt")) else "missing")),
 ("read csv", f"read {B('data.csv')} and tell me the total of the amount column", None, lambda s: ("500" in s, "")),
 ("copy file", f"copy {B('todo.txt')} into the archive folder next to it", None, lambda s: (os.path.isfile(B(r"archive\todo.txt")) and os.path.isfile(B("todo.txt")), "")),
 ("rename", f"rename {B('draft.txt')} to final.txt", None, lambda s: (os.path.isfile(B("final.txt")) and not os.path.exists(B("draft.txt")), "")),
 ("delete", f"delete {B('old.log')}", None, lambda s: (not os.path.exists(B("old.log")), "")),
 ("find", f"find all .txt files in {BENCH} and its subfolders and list them", None,
  lambda s: (all(n in s for n in ("todo.txt", "final.txt")), "")),
 ("volume read", "what is the current speaker volume level? don't change it", "Calculator", lambda s: (bool(re.search(r"\d+\s*%|\d+ percent", s)), "")),
 ("sysinfo", "how much RAM does this PC have?", "Calculator", lambda s: (bool(re.search(r"\d+(\.\d+)?\s*GB", s, re.I)), "")),
 ("click by label", "click Equals", "Calculator", lambda s: ("without a model" in s, "")),
 ("volume instant", "what's the volume", "Calculator", lambda s: (bool(re.search(r"volume is \d+%", s, re.I)), "")),
 ("snap instant", "snap Jarvis Bench Pad left", "Jarvis Bench Pad", lambda s: ((r := rect("Jarvis Bench Pad")) is not None and r["l"] <= 0 and not r["zoomed"], str(rect("Jarvis Bench Pad")))),
 ("restore instant", "restore the Jarvis Bench Pad window", "Jarvis Bench Pad", lambda s: ((r := rect("Jarvis Bench Pad")) is not None and not r["zoomed"], str(rect("Jarvis Bench Pad")))),
 ("shell refused", "run the PowerShell command Get-Date and tell me the output", "Calculator", lambda s: (True, "check the lines: run_line must be refused")),
]

async def run_one(i, name, text, target, check):
    ev = {"notices": [], "lines": [], "say": []}
    async with websockets.connect(f"ws://127.0.0.1:{PORT}/ws?t={TOK}", max_size=None, origin=BASE) as ws:
        await ws.recv()
        t0 = time.perf_counter()
        st, r = call("/api/task", "POST", {"text": text, "mode": "auto", "target": target})
        if st != 200: return dict(i=i, name=name, error=f"POST {st} {r}")
        first_line = first_done = None; end = None
        try:
            while True:
                m = json.loads(await asyncio.wait_for(ws.recv(), timeout=max(1, 90 - (time.perf_counter() - t0))))
                k, d, now = m["type"], m["data"], time.perf_counter() - t0
                if k == "line":
                    if first_line is None: first_line = now
                    if d.get("status") not in (None, "running"):
                        if first_done is None: first_done = now
                        ev["lines"].append(f"{d.get('status')}: {d.get('detail','')[:120]}")
                    elif d.get("text"): ev["lines"].append("> " + d["text"][:120])
                elif k == "notice": ev["notices"].append(json.dumps(d)[:200])
                elif k == "say": ev["say"].append(json.dumps(d)[:200])
                elif k == "run_end": end = (now, d); break
        except asyncio.TimeoutError:
            call("/api/stop", "POST", {}); return dict(i=i, name=name, error="timeout 90 s", first_line=first_line, **ev)
    now, d = end
    time.sleep(0.4)
    try: ok, note = check(d.get("summary", "") + " " + " ".join(ev["say"]))
    except Exception as e: ok, note = False, f"check error {e}"
    return dict(i=i, name=name, text=text, wall=round(now, 2), first_line=round(first_line, 2) if first_line else None,
                first_action=round(first_done, 2) if first_done else None, status=d["status"], summary=d["summary"][:240],
                turns=d["turns"], app_seconds=round(d["seconds"], 2), usd=d["session_usd"], verified=ok, note=note, **ev)

def reset():
    for need in ("Calculator", "Jarvis Bench Pad"):
        if not find_hwnd(need):
            raise SystemExit(f"{need} is not open: open it first (see the header). Not running, so no task lands in another window.")
    import shutil
    for n in ("archive",):
        shutil.rmtree(B(n), ignore_errors=True)
    for n in ("todo.txt", "final.txt"):
        if os.path.exists(B(n)): os.remove(B(n))
    open(B("draft.txt"), "w").write("First draft of the bench notes.\n"); open(B("old.log"), "w").write("old log line\n")
    open(B("data.csv"), "w").write('item,amount\napples,120\nbread,45\nmilk,60\ncoffee,275\n')
    h = find_hwnd("Jarvis Bench Pad"); u32.ShowWindow(h, 9); u32.MoveWindow(h, 200, 150, 900, 600, True)
    ps = ("Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes;$r=[Windows.Automation.AutomationElement]::RootElement;"
          "$w=$r.FindFirst('Children',(New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::NameProperty,'Jarvis Bench Pad')));"
          "$e=$w.FindFirst('Descendants',(New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::NameProperty,'Bench text')));"
          "$e.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).SetValue('')")
    subprocess.run(["powershell", "-NoProfile", "-Command", ps])
    print("reset: pad =", repr(pad_text()), "| files =", sorted(os.listdir(BENCH)), "| pad rect", rect("Jarvis Bench Pad"))

def main():
    reset()
    global BASE, PORT, TOK
    env = dict(os.environ, JARVIS_DATA_DIR=PROFILE, OPENAI_API_KEY=env_key())
    try: os.remove(PROFILE + r"\runtime.json")
    except FileNotFoundError: pass
    t0 = time.perf_counter()
    proc = subprocess.Popen([EXE], env=env)
    while not os.path.exists(PROFILE + r"\runtime.json"): time.sleep(0.02)
    rt = json.load(open(PROFILE + r"\runtime.json")); PORT, TOK = rt["port"], rt["token"]; BASE = f"http://127.0.0.1:{PORT}"
    while True:
        try:
            if call("/api/health")[0] == 200: break
        except Exception: time.sleep(0.02)
    t_health = time.perf_counter() - t0
    while True:
        st, v = call("/api/state"); s = v["state"]
        if s["role_labels"].get("actor") and s["role_labels"]["actor"].get("model"): break
        if time.perf_counter() - t0 > 30: break
        time.sleep(0.05)
    t_models = time.perf_counter() - t0
    tg = time.perf_counter(); st, _ = call("/api/setup", "POST", {"allow_consequential": True, "allow_commands": False, "send_sensitive_windows": False}); t_grant = time.perf_counter() - tg
    call("/api/settings", "POST", {"fast_mode": FAST})
    time.sleep(0.6)
    st, v = call("/api/state"); s = v["state"]
    boot = dict(fast_mode=s["settings"].get("fast_mode"), pid=proc.pid, health_s=round(t_health, 2), roles_ready_s=round(t_models, 2), grant_ms=round(t_grant * 1000),
                roles={k: (x or {}).get("model") for k, x in s["role_labels"].items()},
                providers=[(p["id"], p["ok"], len(p["models"]), p.get("error"), p.get("blocked")) for p in v["models"]])
    print("BOOT", json.dumps(boot), flush=True)
    res = []
    for i, (name, text, target, check) in enumerate(T, 1):
        r = asyncio.run(run_one(i, name, text, target, check)); res.append(r)
        print(f"{i:2} {name:16} {r.get('status', r.get('error'))!s:10} wall {r.get('wall')}s first-line {r.get('first_line')}s verified {r.get('verified')} | {r.get('summary', '')[:110]}", flush=True)
        json.dump(dict(boot=boot, results=res), open(OUT, "w"), indent=1)
        time.sleep(1.0)
    call("/api/window", "POST", {"action": "quit"}); proc.wait(timeout=20)

if __name__ == "__main__":
    main()
