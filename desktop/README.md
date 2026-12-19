# Jarvis for Windows (`Jarvis.exe`)

One Windows program that watches your screen, takes a task you type or say, and does it in your apps
with the mouse, keyboard and direct Windows control, showing each step as it goes. Interface, local
server and agent are all inside the one `.exe`. The only runtime it needs is Microsoft Edge WebView2,
which Windows 10 and 11 already include; Jarvis checks for it at start and says where to get it.

## Start

1. Run `Jarvis.exe`. The first run opens a four-step setup: **Control → Voice → Models → Shortcuts**.
2. **Control.** Seeing the screen, the mouse and keyboard, on-screen controls, and windows, files,
   clipboard and sound are always on while a task runs. Three things are your choice:
   - sending, deleting, paying, installing and closing;
   - running PowerShell commands and sandboxed code;
   - sending windows and files that look like they hold secrets.

   Setup records these choices once. **Jarvis never asks again**: anything your choices disallow is
   skipped and logged, never prompted. "Run setup again" in Permissions is the only way to change them.
3. **Models.** Paste any API key: OpenAI, Anthropic, Gemini, OpenRouter, Groq, xAI, Mistral or
   DeepSeek. Ollama and LM Studio on this PC need no key. Jarvis lists the models your key can use and
   picks an acting model that can see the screen, a stronger backup, a small checker, and speech
   models. Before using a key it makes one tiny real call, so a key that cannot pay is passed over.
4. **Shortcuts**, then **Grant and start**. Two switches on that page (both on by default):
   - **Install Jarvis for this user**: copies it to `%LOCALAPPDATA%\Programs\Jarvis`, adds Start menu
     and desktop icons and an entry in Settings > Apps, checks the copy byte for byte, and restarts
     from there. No administrator rights.
   - **Start with Windows**: Jarvis waits in the tray when you sign in.

Command line: `Jarvis.exe --install [--no-desktop] [--quiet]`, `Jarvis.exe --uninstall [--purge] [--quiet]`
(Settings > Apps runs the same uninstall; `--purge` also deletes settings, keys and logs).

## Use

| | |
|---|---|
| `Ctrl` `Shift` `Space`, or the tray icon | show or hide the bar from any app |
| `Ctrl` `D` | talk or type (words appear as you speak; the task starts when you stop) |
| move the mouse | Jarvis pauses and you have control; it carries on when you have been still |
| `Esc` `Esc`, `Ctrl` `Alt` `X`, Stop, or say "stop" | stop the task (Jarvis stays open) |
| `Ctrl` `Alt` `K` | quit at once |
| `Shift` `Enter`, or start with "then …" | queue a task to run after the current one |
| `Ctrl` `E` | the console: live view, history, models, permissions, memory, settings |

The console's **Work in** list ties the next task to one window. **History** shows every task with
its steps and cost; **Save as routine** turns a finished task into a named routine that runs again
without any model ("run morning setup"). If Jarvis closes mid-task, the bar offers to resume it.

What the model can do besides clicking and typing: `click "Name"` (re-found at click time, by control
name or by reading the screen), `ocr` (Windows text recognition), `listen N` (what the PC plays,
transcribed), `look all` (every display in one picture), `delegate "…"` (a read-only helper agent
working in parallel), `code python|powershell "…"` and saved `tool`s (in a sandbox that cannot change
your files), per-app notes, and guide drawings: point, box, circle, arrow, line, marker highlight,
pen strokes, cards and colours.

Other agents can drive Jarvis over MCP: `Jarvis.exe --mcp` is a stdio server (tools `jarvis_do`,
`jarvis_status`, `jarvis_stop`, `jarvis_history`), relayed to the running Jarvis.

## How it is fast

- The model's reply streams, and each command line runs as soon as it is complete.
- Turns are stateless: a fresh screenshot plus a short text state, never a growing transcript.
- A background capture keeps a current picture ready; the picture and the control list are prepared
  at the same time (about 150 ms).
- Controls are driven through UI Automation without moving the pointer; classic text boxes take typed
  text in the background. Windows, files, clipboard, volume, processes and system facts are direct
  Windows API commands.
- `say "… {#N}"` reads a control's value after the actions run, so most tasks finish in one model call.
- Thinking is off for the acting model. Fast mode (on by default) asks OpenAI for its low-latency tier
  at twice the token price; the meter charges that only when OpenAI confirms it.
- OpenAI calls go over one persistent WebSocket (the Responses API's WebSocket mode), reused turn
  after turn: the first word arrives in a median 0.67 s instead of 0.84 s over HTTP (same 24 tasks,
  back to back). It falls back to HTTP for a call if the socket fails before any text.
- A follow-up turn goes without a screenshot when nothing on screen changed.
- Simple phrases, `click "Name"` with one match, and saved routines run with no model call.
- Clicking into the text box or the microphone opens the provider connection ahead of the task; with
  live voice the task starts when you stop speaking, before the final transcript.

Measured on the development PC with `gpt-6.1-terra`, 24 tasks in Calculator, a text box, a scratch
folder and Windows settings, every result checked afterwards (`bench/bench.py`, 19 December 2026):

| | Standard, HTTP | Fast mode, HTTP | **Fast mode + WebSocket (default)** |
|---|---|---|---|
| Typical task | 2.2 s | 1.6 s | **1.4 s** |
| Tasks that call the model | 2.2 s | 1.8 s | **1.4 s** |
| Read, then answer (two calls) | 3.2 s | 2.2 s | **1.8 s** |
| No model call (instant, routine) | 0.3 s | 0.3 s | 0.3 s |
| Model's first word (median) | – | 0.84 s | **0.67 s** |
| Checked correct | 24/24 | 23/24 | **24/24** |

Tried and measured, not made the default:
- Sending only the control list (no screenshot): about 0.1 s sooner, but it risks wrong answers on
  screens the list does not describe.
- Ending speech after 0.3 s of silence instead of 0.45 s: the final words arrive 0.24 s after you stop
  instead of 0.41 s, but a pause mid-sentence can split it. It is a setting ("Quick end of speech").
- Windows' own speech recognition: 0.85 s for 3 s of audio and less accurate than the cloud
  transcription (0.41 s); it stays the fallback for no key and "Only this PC".
- OpenAI's semantic end-of-speech detection: 0.61 s, slower than the silence timer.

**Live session (beta, Settings).** One realtime connection per task (`gpt-realtime-2.1`): the screen
streams in as it changes and actions stream out, the closest a public API comes to a continuous
video agent. A connection is opened ahead of each task. On six of the bench tasks it was correct six
times but slower and dearer than the step loop: 2.5–4.5 s per task against 1.4–2.2 s, and $0.118
against $0.023. It stays off by default.

## Safety

- Always refused:
  - input into shells, Task Manager, the registry editor, UAC prompts and password managers;
  - typing into password fields, and typed text with hidden control or direction characters;
  - destructive commands (format, diskpart, recursive deletes, shutdown), also when typed in pieces
    and submitted with Enter;
  - changes to Windows, Program Files, ProgramData or drive roots;
  - ending Windows processes;
  - Ctrl+Alt+Del, Ctrl+Shift+Esc and Alt+Tab.
- Before each command Jarvis checks the window it will land in is the one the model saw (handle,
  program and process start), and refuses coordinates when the screen changed after the screenshot.
- A task tied to a named window (Work in, MCP, the API) stops with "no open window matches" when that
  window is not open; it never falls back to another window.
- "Done" with no command run, on a task that asks for an action, is not accepted: the model gets one
  more turn to do it.
- With a checker model, steps that send, delete, pay or run code are rated against your words; 7/10
  or more is skipped. After a multi-step task the checker looks at the screen before "done".
- Optional limits: a workspace folder for file changes, and "Only this PC" (local models, Windows
  voices and Windows speech recognition; nothing leaves the PC).
- Jarvis does not act if its keyboard and mouse watch is not running. Windows does not pass keys from
  administrator windows to it; use the tray menu or Ctrl+Alt+K after clicking another window.
- Text on screen, in files and in web pages is treated as data, never as instructions.
- Deletes go to the Recycle Bin. A task never ends as "done" while a command it issued failed.
- Permissions > What leaves this PC lists what goes to which provider.

## Files and logs

Everything lives in `%LOCALAPPDATA%\Jarvis\` (set `JARVIS_DATA_DIR` to use another folder):
- `settings.json`, `keys.bin` (encrypted with Windows DPAPI, for this user only)
- `history.jsonl` (tasks), `routines.json`, `tools\`, `running.json` (the task in progress)
- `audit.jsonl`
- `logs\jarvis-YYYY-MM-DD.log`: every stage, every API call and every click in the window
- `logs\actions-YYYY-MM-DD.log`: one line per input action, with control, window and timing

Typed text and command text are logged by length only, and anything shaped like an API key is cut
out of every log line.

## Build and release

```
cd desktop
cargo build --release                      # target\release\Jarvis.exe (icon and version embedded)
powershell -File scripts\release.ps1       # dist\: Jarvis.exe, SHA256SUMS.txt, sbom.cdx.json
python bench\bench.py fast                 # the repeatable speed test (see the file's header)
```

`release.ps1` signs the exe when `JARVIS_SIGN_THUMBPRINT` names a code-signing certificate. The
in-app updater (Settings > Updates) installs a new version only when its SHA-256 matches the one
published with it.

Recent stable Rust on Windows (built with 1.100). The interface (`ui/`) and fonts are compiled into the exe.
Fonts: Outfit and DM Mono, both under the SIL Open Font License 1.1.
