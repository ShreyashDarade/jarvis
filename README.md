# Jarvis

> **New: `Jarvis.exe`**, a single Windows program that sees the screen and operates your apps, with
> live step-by-step display and streaming voice. Get it from Releases; see [desktop/README.md](desktop/README.md).
> The rest of this page describes the earlier browser-based voice assistant in `frontend/`, `backend/` and `ai/`.

A voice assistant for your own Windows PC, built on OpenAI's live voice models (`gpt-realtime-*` or `gpt-live-*`, chosen from the live model list). You talk to it; it opens apps,
reads and writes files, runs code in a sandbox, and — if you turn it on — reads your screen and
clicks, types and presses keys in other windows. You decide what it may do **once**, at first-run setup, and it never asks again.

```
browser (frontend/) --ws--> Go gateway (backend/) --ws, loopback + secret--> Python AI (ai/) --ws--> OpenAI voice model
```

| Layer | Language | Responsibility |
|---|---|---|
| `frontend/static` | vanilla ES modules (no build step) | mic/speaker, first-run setup, model pickers, KILL button |
| `backend/` | Go | the only network-facing piece: Host/Origin/token checks, message allowlist, relays to the AI, starts/stops the AI process, kill switch, gateway log |
| `ai/` | Python | the model session, model factory, tools, safety gate and setup policy, audit and AI logs |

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
  dialogs, control characters in typed text, and system-wide shortcuts (Alt+Tab, Ctrl+Alt+Del, the
  Windows key).
- **Agents:** `delegate_task` hands a task to a specialist agent (`coder`, `analyst`, or an ad-hoc one
  the model defines on the spot with read-only tools).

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
- **Audit log:** every tool call, skip, denial and setup change is appended to `jarvis_audit.log`.
  Typed text is logged by length only, never its content.

## Models

Jarvis asks each provider which models your key can use and offers only what comes back, with no built-in
menu. With `OPENAI_API_KEY` (environment or the repo-root `.env`) it lists `/v1/models`; the voice model
defaults to `gpt-realtime-2.1`, then `gpt-realtime-2`, `gpt-realtime`, then the newest `gpt-live-*`, and the
agent and code models are chosen the same way. Pick different ones in the **Models** panel (saved for next
time); Refresh re-queries the providers. `gpt-realtime-*` models use the Realtime API (the model calls tools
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
`JARVIS_CODE_MODEL`, `JARVIS_VOICE_MODEL` (optional overrides of the live-list defaults), `JARVIS_VOICE` (default `marin`),
`JARVIS_STATE_DIR`, `JARVIS_GATEWAY_LOG`, `JARVIS_AI_LOG`,
`JARVIS_WORKSPACE`, `JARVIS_SANDBOX_IMAGE`, `JARVIS_DOCKER_CONTEXT`, `JARVIS_NO_BROWSER`,
`JARVIS_WINDOWS_UI_CONTROL` (`1` default, `0` to disable).

### Code sandbox (Docker)

Install Docker Desktop, start it once, and run `docker pull python:3.12-slim`. Jarvis finds
`docker.exe` on PATH or in Docker's standard install folder, prefers Docker Desktop's own
connection, and ignores a stray `DOCKER_HOST` such as `tcp://localhost:2375`. The UI shows "Code
sandbox: ready" or "off" when a session starts. Without Docker, code never runs on your PC.

## Known limitations

- `read_screen`'s OCR path depends on the target app's content actually being visible and legible;
  it won't find a button inside a panel that isn't open, and third-party app startup can be flaky
  independent of anything here (observed with Cursor during testing).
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
