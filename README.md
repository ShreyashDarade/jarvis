# Jarvis

This repository holds two Windows assistants that share the same feature list
(`COMBINED_FEATURES_JARVIS_SKYDIVE_FREEFALL.md`):

| | `Jarvis.exe` (recommended) | Browser assistant |
|---|---|---|
| Where | [`desktop/`](desktop/README.md), one Rust program | `frontend/` + `backend/` (Go) + `ai/` (Python) |
| How it works | sees the screen, streams command lines from a vision model, acts as each line arrives | a live voice session with tools |
| Install | download `Jarvis.exe` from Releases; setup installs it for your user (Start menu, desktop icon, Settings > Apps) | `start.ps1` |
| Speed (24 checked tasks, `gpt-6.1-terra`) | 1.4 s median task, 0.3 s for no-model commands | depends on the voice model |

**`Jarvis.exe` in one paragraph.** Press Ctrl+Shift+Space anywhere and type or say a task. Jarvis
looks at the window you used last (screenshot plus the list of on-screen controls), asks a vision
model, and runs each command line the moment it arrives: clicks, typing, keys, windows, files,
clipboard, volume, text recognition, the PC's sound, sandboxed code, helper agents and on-screen
guide drawings. Permissions are decided once at setup and never asked again. A small checker model
confirms "done" and rates risky steps; history, routines, a task queue, resume after a crash, an MCP
server, a tray icon and verified updates are built in. Full guide: [desktop/README.md](desktop/README.md).

## The browser assistant (`frontend/`, `backend/`, `ai/`)

A voice assistant for your own Windows PC, built on OpenAI's live voice models (`gpt-realtime-*` or `gpt-live-*`, chosen from the live model list). You talk to it; it opens apps,
reads and writes files, runs code in a sandbox, and — if you turn it on — reads your screen and
clicks, types and presses keys in other windows. You decide what it may do **once**, at first-run setup, and it never asks again.

```
browser (frontend/) --ws--> Go gateway (backend/) --ws, loopback + secret--> Python AI (ai/) --ws--> OpenAI voice model
```

| Layer | Language | Responsibility |
|---|---|---|
| `frontend/static` | vanilla ES modules (no build step) | mic/speaker, first-run setup, model pickers (voice, agent, code, checker), typed requests and queue, History & privacy panel, resume banner, KILL and Stop |
| `backend/` | Go | the only network-facing piece: Host/Origin/token checks, message allowlist, relays to the AI, starts/stops the AI process, kill switch (Ctrl+Alt+K), stop hotkey (Ctrl+Alt+X), gateway log |
| `ai/` | Python | the model session, model factory, tools, safety gate and setup policy, checker model, memory (history, routines, notes), request queue, MCP server, audit and AI logs |

## ⚠️ What this can actually do to your machine

This is not a sandboxed toy. Read this before you run it or hand anyone else the link.

- **It can run shell commands** (`run_shell_command`, PowerShell) and **read or write files on disk**
  (`read_system_file` / `write_system_file` / `file_ops`), not just inside a workspace folder, if you allowed
  them at setup. Windows and program folders, drive roots, credential stores (`.env`, `.ssh`, browser
  profiles, ...) and Jarvis's own code are always protected.
- **With Windows UI control on** (the default), it can click, type, and press keys in whatever
  window it focuses, manage windows (minimize, maximize, move, resize, close), and read your screen with
  OCR to find buttons by their visible label.
- **There are no per-action approvals.** The one permission step is the **first-run setup screen**
  (see "Permission model"). After that, whatever you allowed just runs, and the only way to change it is
  the **Run setup again** button.
- Run it with an account that has only the privileges you're comfortable handing to it, and treat the
  audit log (`jarvis_audit.log`) as the record of what it actually did.

## What it can do

- **Apps and the web:** open any installed app by name (fuzzy, speech-mishearing-tolerant
  matching against the real Start Menu list — not a fixed list of apps), bring an already-open
  window to the front (`focus_window`), open http(s) URLs.
- **Files:** read/write inside a `workspace/` folder (safe, path-confined), or anywhere on disk via
  `read_system_file`/`write_system_file`, plus `file_ops` (list, copy, move, send to the Recycle Bin), with protected system paths refused.
- **PC controls:** `manage_window` / `list_windows` (minimize, maximize, restore, close, move, resize), `clipboard` (get/set),
  `volume` (get/set/mute), `list_processes`, `system_info`.
- **Code:** delegates to a `coder` agent (the code model you pick, default chosen from the live model list) that writes and runs Python in an
  isolated Docker container — no network, read-only root filesystem, non-root user, memory/CPU/pid
  limits, hard timeout. Disabled entirely if Docker isn't running; never falls back to the host.
- **Shell and system files:** `run_shell_command`, `read_system_file`, `write_system_file` — see the
  warning above.
- **Windows UI control** (on by default, `.\start.ps1 -NoWindowsUi` to turn off): `inspect_active_window`,
  `focus_window`, `read_screen` (native control text + OCR), `click_in_window`, `type_in_window`,
  `press_key_in_window`. Clicking/typing by a visible label (`find_text`) looks up the position fresh
  at the moment of the action, not from an earlier look, so it stays correct in windows whose content
  can move (a chat panel, for example). Refuses input to command shells, terminals, and system
  dialogs, control and invisible characters in typed text, and system-wide shortcuts (Alt+Tab,
  Ctrl+Alt+Del, the Windows key). `ocr_screen` reads all text in a window with Windows' built-in text
  recognition (no Tesseract needed) and returns each line with click coordinates.
- **Agents:** `delegate_task` hands a task to a specialist agent (`coder`, `analyst`, or an ad-hoc one
  the model defines on the spot with read-only tools).

## Requests, queue and stop

Besides talking, you can **type a request** in the Conversation panel (Send), or send one over MCP. These run on the
agent model with the same tools, safety gate, setup policy and checker as the voice session, one at a time.

- **Queue:** while Jarvis is busy (a typed request, or a voice tool call in flight), text that starts with
  "then …" / "after that …" / "next …", or the **Queue** button (Shift+Enter), waits and runs next. Plain text
  sent while busy is refused with a hint; it is not run in parallel. Spoken "then …" is not queued: the voice model
  has already heard it.
- **Stop:** the words "stop", "cancel that", "never mind" (typed or spoken), the Stop button, **Ctrl+Alt+X**
  anywhere, or MCP `jarvis_stop` cancel the running request, the voice model's tool calls in flight (a running
  shell command is ended too) and clear the queue, without closing the app. A spoken stop word still reaches the
  voice model (it listens continuously); Jarvis cancels its reply and its calls. With `gpt-live-*` voice models only
  the tool calls are cancelled, not the reply.
- **Checker model:** a small, cheap model (default: the nano tier the key lists, e.g. `gpt-5.4-nano`; pick another in
  Models) rates each consequential step (send, delete, pay, close, overwrite, run a command or code) 0-10 against
  your request. 7 or more is skipped and logged like any other call setup did not allow. If it cannot answer, the
  step goes ahead as setup allowed. Settings toggle: *Check risky steps*.
- **Typed text is checked twice:** control characters and invisible direction/zero-width marks are refused, and the
  text typed since the last click is checked again for destructive commands when Enter submits it.
- **Resume:** the request in progress is checkpointed; if Jarvis dies mid-request, the next start shows a banner
  with **Resume** (it carries on from what is already done) or Dismiss.

## Memory, routines and tools

Everything is in the state folder (`%LOCALAPPDATA%\Jarvis\web`, or `JARVIS_STATE_DIR`) and never leaves the PC.
Open **History & privacy** in the header:

- **History:** `history.jsonl`, one line per finished request (spoken, typed, MCP, routine, resume): words, what ran
  and how it ended, searchable. The log files still never hold conversation text; this file is the one place it is
  kept (turn it off with *Keep a history*). Typed text needed to repeat a request is kept here too.
- **Routines:** open a finished entry and **Save as routine**. Saying or typing the routine's name replays its
  successful tool calls with no model (windows are found again by program and title). If a step fails, the model
  takes over. Requests that used `delegate_task` cannot be saved.
- **Notes per program:** the model saves them with `save_app_note`; they come back to it in the result of
  `focus_window` / `inspect_active_window` while that program is in front. Delete them per program.
- **Saved tools:** `create_tool` now keeps the script (name, schema, code) in `tools/`, and later sessions load it.
  They run only in the Docker sandbox, so they need Docker like `run_code` does.
- **Delete notes and history** shows how many notes and history entries will go, and deletes only those; routines
  and saved tools stay.
- **What leaves this PC:** built from the models you picked: what goes to which model (voice, agent, code,
  checker), what only lists models, and what stays here.

## MCP server

`python -m jarvis_ai.mcp` (run from `ai/`) is a stdio MCP server for other agents (Claude Code, editors). It relays
to the Jarvis that is already running (the AI service writes `runtime.json` in the state folder). Tools:
`jarvis_do` (run a request; queued if busy), `jarvis_status`, `jarvis_stop`, `jarvis_history`. Requests run under
the same one-time setup policy; there is no approval step.

## Permission model

Permissions are asked **once**, on the first-run setup screen, and never again. There are no approval
cards and no modes. The setup choices are saved in `%LOCALAPPDATA%\Jarvis\web\settings.json`
(override the folder with `JARVIS_STATE_DIR`):

| Setup choice | Covers |
|---|---|
| Consequential actions | send, delete/recycle, close windows, overwrite files, install |
| Shell commands | `run_shell_command` |
| Sandboxed code | `run_code`, `create_tool`, the `coder` agent (also needs Docker) |
| Screen reading | `read_screen`, `find_text` clicks/typing, clipboard reading |

- **Skipped, not prompted:** anything the saved policy disallows is skipped. The model is told why
  (`skipped: ... setup did not allow that`) so it can tell you in one sentence, and the skip is written to
  the audit log and the AI log.
- **Hard denies always apply**, whatever you chose: destructive commands (format, shutdown, recursive
  deletes, registry deletes, `iex`, encoded commands, ...), input into shells, password managers and
  system dialogs, system shortcuts (Alt+Tab, Ctrl+Alt+Del), and protected paths.
- **Run setup again** (left panel) is the only way to change the policy; it ends the current session first.
- **Kill switch:** the red button, **Ctrl+Alt+K** anywhere, or Ctrl+C. Stops the AI process tree and
  any sandbox containers. Apps it already opened (e.g. Notepad) belong to Windows and stay open.
  **Ctrl+Alt+X** is the gentler one: it stops the current work and keeps the app running.
- **Audit log:** every tool call, skip, denial and setup change is appended to `jarvis_audit.log`.
  Typed text is logged by length only, never its content. Anything shaped like an API key (`sk-…`, `AIza…`,
  `gsk_…`, `xai-…`, `Bearer …`, `gh?_…`) is cut out of every log line, the audit log, history and checkpoints.

## Models

Jarvis asks each provider which models your key can use and offers only what comes back, with no built-in
menu. With `OPENAI_API_KEY` (environment or the repo-root `.env`) it lists `/v1/models`; the voice model
defaults to `gpt-realtime-2.1`, then `gpt-realtime-2`, `gpt-realtime`, then the newest `gpt-live-*`, and the
agent and code models are chosen the same way. Pick different ones in the **Models** panel (saved for next
time); Refresh re-queries the providers. The **checker** role defaults to the cheapest nano/mini chat model the key lists. `gpt-realtime-*` models use the Realtime API (the model calls tools
itself, lowest latency); `gpt-live-*` models use the live-session API with a backend agent model.
`ANTHROPIC_API_KEY` and `GEMINI_API_KEY` are used to list those providers' live models in the UI; the agents
themselves run on OpenAI only.

## Logs

- `jarvis_gateway.log`: gateway stages, HTTP requests (path only, never the token) and **every UI click**.
- `jarvis_ai.log`: AI service stages, setup, model discovery, session events, every tool run/skip/denial, and
  every UI click.
- `jarvis_audit.log`: the security audit trail. All three are in the repo root and git-ignored; no key or
  token is ever written to them, and conversation text is never logged.

## Run (Windows)

```
.\start.ps1                # builds the gateway and starts everything; opens http://127.0.0.1:8765
.\start.ps1 -NoWindowsUi    # same, with click/type/key-press in other windows turned off
.\stop.ps1                  # stops the gateway, the AI service, and any sandbox containers
```

Requires `OPENAI_API_KEY` in your environment or in a repo-root `.env` file. The gateway starts the Python service itself and
locates the project folder from its own path, so it can be launched from anywhere.

Python dependencies: `pip install -e ai[windows-ui]` (the `windows-ui` extra is only needed for
`read_screen`'s OCR path; everything else works without it).

Environment variables: `JARVIS_PORT`, `JARVIS_AI_PORT`, `JARVIS_PYTHON`, `JARVIS_BACKEND_MODEL`,
`JARVIS_CODE_MODEL`, `JARVIS_CHECKER_MODEL`, `JARVIS_VOICE_MODEL` (optional overrides of the live-list defaults), `JARVIS_VOICE` (default `marin`),
`JARVIS_STATE_DIR`, `JARVIS_GATEWAY_LOG`, `JARVIS_AI_LOG`,
`JARVIS_WORKSPACE`, `JARVIS_SANDBOX_IMAGE`, `JARVIS_DOCKER_CONTEXT`, `JARVIS_NO_BROWSER`,
`JARVIS_WINDOWS_UI_CONTROL` (`1` default, `0` to disable).

### Code sandbox (Docker)

Install Docker Desktop, start it once, and run `docker pull python:3.12-slim`. Jarvis finds
`docker.exe` on PATH or in Docker's standard install folder, prefers Docker Desktop's own
connection, and ignores a stray `DOCKER_HOST` such as `tcp://localhost:2375`. The UI shows "Code
sandbox: ready" or "off" when a session starts. Without Docker, code never runs on your PC.

## Known limitations

- `read_screen`'s Tesseract OCR path depends on the target app's content actually being visible and legible;
  it won't find a button inside a panel that isn't open, and third-party app startup can be flaky
  independent of anything here (observed with Cursor during testing).
- Typed requests, the queue, routines, the checker and MCP need the agent model (`gpt-5.x` etc.); they run
  next to the voice session, not through it, so a typed request is a separate conversation from the spoken one.
- Saved tools and `run_code` need Docker; without it they report that code cannot run.
- `focus_window` matches names fuzzily, so a name that is not open can bring a similarly named window forward.
- The app-name matcher is deliberately generic (consonant-skeleton phonetic matching, not a
  per-app list), so it generalizes to any installed app, but it's still a heuristic and can ask you
  to disambiguate between close names.

## Tests

```
cd backend && go test ./...      # the sandbox-reaper test uses a real container and skips without Docker
```

The Python tests in `ai/tests` predate the one-time-setup policy (they exercise the removed approval
modes) and need rewriting against `policy/safety.py` before they run again.

## License

MIT — see [LICENSE](LICENSE).
