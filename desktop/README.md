# Jarvis for Windows (`Jarvis.exe`)

One Windows program that watches your screen, takes a task you type or say, and does it in your apps
with the mouse, keyboard and direct Windows control, showing each step as it goes. Interface, local
server and agent are all inside the one `.exe`. The only runtime it needs is Microsoft Edge WebView2,
which Windows 10 and 11 already include; Jarvis checks for it at start and says where to get it.

## Start

1. Download and run **`JarvisSetup.exe`** from Releases. It is a normal installer (Welcome, Options,
   Install, Finish) that installs for your user in `%LOCALAPPDATA%\Programs\Jarvis`, with a Start
   menu entry, an optional desktop icon, an optional start-with-Windows entry and an entry in
   Settings > Apps. It checks the copied program byte for byte. No administrator rights.
   `JarvisSetup.exe /S` installs silently.
2. Jarvis opens its one-time setup: **Install** (skipped when installed) → **Control** → **Voice** →
   **Models** → **Finish**. Seeing the screen, the mouse and keyboard, on-screen controls, and windows,
   files, clipboard and sound are always on while a task runs. Three things are your choice:
   sending, deleting, paying, installing and closing; running PowerShell commands and sandboxed
   code; sending windows and files that look like they hold secrets. Setup records these once and
   **Jarvis never asks again**: anything your choices disallow is skipped and logged.
3. **Models.** Paste any API key (pick the provider if Jarvis cannot tell it from the key): OpenAI,
   Anthropic, Gemini, OpenRouter, Groq, xAI, Mistral or DeepSeek. Ollama and LM Studio on this PC
   need no key. Jarvis lists the models your key can use, gives each role a model that suits it, and
   shows the five roles as model cards right in setup. Each card shows what that model can do and
   only the settings it takes (reasoning level, Fast mode, connection, cache). Every request
   follows the card. Before using a key it makes one tiny real call,
   so a key that cannot pay (no credit) is shown as refused and passed over.

Opening Jarvis again while it runs brings the running window forward. Uninstall from Settings >
Apps (`Jarvis.exe --uninstall [--purge] [--quiet]`).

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

**How each request fits the model.** A model's profile comes from what its provider lists (Anthropic's
effort and thinking capabilities, OpenRouter's supported parameters) and from its family's published
API (GPT-5 and GPT-6 take reasoning levels; GPT-4.x takes none). Your choices on its card are layered
on top, and so is anything the model refused before (kept in `model_caps.json`). From that, each call
gets:

- **Reasoning:** `reasoning_effort` (Chat Completions), `reasoning.effort` (Responses and Realtime),
  `output_config.effort` with adaptive thinking (Anthropic), or `thinkingLevel` / `thinkingBudget`
  (Gemini). When the model takes no reasoning setting, nothing is sent.
- **Output room:** more for higher reasoning levels.
- **Fast mode** (`service_tier`), only on models that take it.
- **Caching:** `prompt_cache_key` (OpenAI) or a cache breakpoint (Anthropic).

**The live hub: how Jarvis works.** One session per live model stays open (`src/providers/front.rs`).
Three streams run through it at once, as in Skydive:

- **Video.** While the microphone is on, a frame goes in whenever the screen changes (at most about
  twice a second), and one with the window's controls goes in as you start to speak. During a task,
  the task streams frames with their controls. Frames carry item ids, and only the newest three are
  kept (`conversation.item.delete`), so context and cost per answer stay flat.
- **Audio.** The microphone streams in continuously. The session's own end-of-speech detection
  starts an answer, and also lets you interrupt.
- **Actions.** The model's `act` arguments are decoded as they stream (`streamed_lines`), and each
  command line runs the moment it is complete. The results go back as the tool's output, with a
  fresh frame.

A spoken request starts a task when the model begins to answer. A typed request attaches a task to
the same session. Instant commands and saved routines still run first, with no model. The session
is replaced between tasks after 25 minutes or 24,000 tokens of context, and closes after 10 minutes
with the microphone off.

The older loop (one request per step: a screenshot, the reply's lines, the next screenshot) runs
only when no live model is available. That means no OpenAI key, **Only this PC**, or a session
that could not be reached before anything was done.

## How complete it is

Of the 172 planned features, 153 are done, 11 are partly done and 3 are missing (5 do not apply to
this design): 94.9%. Each feature, with the code that implements it, is in
[../FEATURE_STATUS.md](../FEATURE_STATUS.md).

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

## What it is built with

Versions as built and tested for this release (19 December 2026, Windows 11 build 26300).

**Toolchain and runtime**

| | Version |
|---|---|
| Rust / Cargo | 1.100.0 (edition 2021), release profile: opt-level 3, thin LTO, strip, panic=abort |
| Windows SDK resource compiler (icon, version info) | 10.0.26100.0 |
| Microsoft Edge WebView2 runtime (the window) | 159.0.4402.55 tested; 100 or newer required |
| Python (only for `bench/bench.py`) | 3.11 with `websockets` 15.0.1 |

**Rust crates** (from `Cargo.lock`)

| Crate | Version | Used for |
|---|---|---|
| tokio | 1.54.2 | async runtime |
| axum / hyper | 0.8.9 / 1.13.1 | local HTTP and WebSocket API for the window |
| reqwest / rustls | 0.12.28 / 0.23.49 | HTTPS calls to model providers (TLS in Rust, no OpenSSL) |
| tokio-tungstenite | 0.26.2 | WebSockets to OpenAI (Responses, Realtime, live transcription) |
| wry / tao / webview2-com | 0.50.5 / 0.32.8 / 0.36.0 | the window (WebView2) and its event loop |
| windows | 0.61.3 | every Windows API below |
| serde / serde_json | 1.0.230 / 1.0.157 | settings, API messages |
| image / tiny-skia / fontdue | 0.25.10 / 0.11.4 / 0.9.5 | JPEG screenshots, the on-screen overlay and its text |
| regex / parking_lot / futures-util / anyhow / base64 / rand | 1.13.2 / 0.12.5 / 0.3.34 / 1.0.105 / 0.22.1 / 0.8.8 | |
| sha2 | 0.10.9 | install copy check and update verification |
| winresource (build only) | 0.1.34 | embeds the icon and version details |

**Windows APIs** (through the `windows` crate; nothing extra to install): UI Automation
(`IUIAutomation`, cached tree reads and patterns), `SendInput`, low-level keyboard and mouse hooks,
GDI screen copy, DWM, `Windows.Media.Ocr` (text recognition), SAPI 5.4 in-process recogniser
(on-device speech recognition), `Windows.Media.SpeechSynthesis` (Windows voices), WASAPI loopback
(the PC's sound), DPAPI (key encryption), Job Objects with a low-integrity token (the code sandbox),
`Shell_NotifyIcon` (tray), `IShellLink` and the registry (install, start with Windows).

**Model APIs** (all chosen at run time from what your key lists; these are the defaults with an OpenAI key)

| Role | Default model | API |
|---|---|---|
| Acts | `gpt-6.1-terra` (Fast mode) | Responses API over WebSocket (`wss://api.openai.com/v1/responses`), HTTP Chat Completions as fallback |
| Backup | `gpt-6.2-sol` | same |
| Checks (done, risky steps) | `gpt-5.4-nano` | Chat Completions |
| Live model | `gpt-live-1.2`: hears you and hands the work with the frames to **Acts** (in a spoken comparison it finished tasks in 7.8 s against 13.1 s, at a twelfth of the cost); `gpt-realtime-2.1` hears, sees and acts in one session. Your words are shown by `gpt-live-transcribe` inside the session | Realtime WebSocket `/v1/realtime?model=` (server end-of-speech detection), or `/v1/live/sessions` with Responses delegation |
| Words, without a live model | `gpt-live-transcribe` (also `gpt-transcribe`, `gpt-realtime-whisper`, Groq, Gemini and Mistral speech models) | Realtime transcription WebSocket, `/v1/audio/transcriptions` |
| Speaks (only with Speak replies on; off by default) | `gpt-4o-mini-tts` | `/v1/audio/speech` |

Other providers use their own APIs: Anthropic Messages (`anthropic-version: 2023-06-01`), Gemini
`streamGenerateContent` (v1beta), and the OpenAI-compatible Chat Completions of OpenRouter, Groq,
xAI, Mistral, DeepSeek, Ollama and LM Studio. MCP: protocol version 2025-06-18 over HTTP and stdio.

Fonts: Outfit and DM Mono (SIL Open Font License 1.1). Release files: CycloneDX 1.5 SBOM listing all
419 components with licences (`sbom.cdx.json`).

## Build and release

```
cd desktop
cargo build --release                      # target\release\Jarvis.exe (icon and version embedded)
powershell -File scripts\release.ps1       # dist\: JarvisSetup.exe, Jarvis.exe, SHA256SUMS.txt, sbom.cdx.json
python bench\bench.py fast                 # the repeatable speed test (see the file's header)
```

`release.ps1` signs the exe when `JARVIS_SIGN_THUMBPRINT` names a code-signing certificate. The
in-app updater (Settings > Updates) installs a new version only when its SHA-256 matches the one
published with it.

The interface (`ui/`) and fonts are compiled into the exe.
