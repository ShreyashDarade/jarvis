# Jarvis

Jarvis is an assistant that uses your Windows PC for you. You type or say what you want, for
example "put the total of report.csv in a new file" or "maximise Excel", and Jarvis does it: it looks
at the screen, then clicks, types, opens apps and works with files the way you would.

You can watch every step while it works, and you can take over at any moment by moving the mouse.

This repository holds two versions of Jarvis. Both follow the same 172-feature plan.

| | **Jarvis.exe** (use this one) | Browser version |
|---|---|---|
| What it is | one Windows program | a web page plus two background programs |
| How you talk to it | type or speak | mostly speak |
| How you install it | download and run `JarvisSetup.exe` | needs Python and Go installed, then `start.ps1` |
| Code | [`desktop/`](desktop/) | [`frontend/`](frontend/), [`backend/`](backend/), [`ai/`](ai/) |
| Full guide | [desktop/README.md](desktop/README.md) | the second half of this page |

The rest of the first half is about **Jarvis.exe**.

---

## Install Jarvis.exe

You need Windows 10 or 11 and an API key from an AI provider (OpenAI is the one tested most).

1. Download **`JarvisSetup.exe`** from the [Releases page](https://github.com/ShreyashDarade/jarvis/releases).
2. Run it. Windows may warn that the file is not signed. Choose **More info**, then **Run anyway**.
3. The installer has four pages, like any Windows installer:
   - **Welcome** says what Jarvis is (and, if an older Jarvis is installed, that it will be replaced
     with your settings kept).
   - **Options**: a desktop icon, and whether Jarvis starts with Windows. The Start menu entry is
     always added.
   - **Install** shows each step as it happens and checks the copied program byte for byte.
   - **Finish** opens Jarvis.

   It installs for your Windows user only, in `%LOCALAPPDATA%\Programs\Jarvis`. It needs no
   administrator rights and adds no services.
4. The first time Jarvis opens, it walks you through a short setup, once:
   - **Control:** seeing the screen and using the mouse and keyboard are always on. You choose
     whether it may send, delete, pay or close things; whether it may run PowerShell commands and
     code; and whether it may look at windows that seem to contain passwords or keys.
   - **Voice:** allow the microphone if you want to talk to it.
   - **Models:** paste your API key. Jarvis asks the provider which AI models your key can use and
     gives each job a model that suits it. You can change any of them right there. Keys already set
     in Windows are listed with whether they work (for example "no credit").
   - **Finish:** the shortcut keys. Press **Grant and start**. Jarvis never asks again.

To remove Jarvis: Windows **Settings > Apps > Jarvis > Uninstall**. Your settings stay in
`%LOCALAPPDATA%\Jarvis` unless you delete that folder.

For IT departments: `JarvisSetup.exe /S` installs silently (add `--no-desktop` or `--no-startup`), and
`Jarvis.exe --uninstall --quiet` removes it silently. `Jarvis.exe` on its own also works without
installing; its setup then offers to install it as the first step.

If you open Jarvis while it is already running, the running window comes to the front.

## Use it

Press **Ctrl+Shift+Space** from any app. A bar appears at the top of the screen. Type what you want
and press Enter, or press **Ctrl+D** and speak.

| Key | What it does |
|---|---|
| Ctrl+Shift+Space | show or hide Jarvis |
| Ctrl+D | start or stop talking |
| move the mouse or press a key | Jarvis pauses; it carries on when you stop |
| Esc twice, or Ctrl+Alt+X, or say "stop" | stop the current task |
| Ctrl+Alt+K | close Jarvis immediately |
| Shift+Enter, or start with "then …" | run a task after the current one |
| Ctrl+E | open the full window: live view, history, models, settings |

Things you can ask:

- "Open Notepad and write a shopping list: milk, bread, eggs"
- "What is 64 times 12?" (it uses the Calculator and reads the answer)
- "Snap this window to the left" or "maximise Chrome"
- "Copy every PDF in Downloads into a folder called Invoices"
- "How much RAM does this PC have?"
- "Show me where the settings button is" (it draws on the screen instead of clicking)

If you do something often, open the **History** tab, pick the finished task and press **Save as
routine**. After that, saying the routine's name repeats it in a fraction of a second, without
asking the AI again.

## What Jarvis will and will not do

- It only does what you allowed at setup. Anything you did not allow is skipped and written to the
  log. It never pops up a question in the middle of a task.
- It never types into command prompts, password managers, password boxes or Windows security
  prompts, and it refuses commands that wipe disks or shut the PC down, whatever you allowed.
- Text it reads on screen or in files is treated as information, never as orders. A web page that
  says "delete all files" cannot make it do so.
- Deleted files go to the Recycle Bin.
- Your API keys are stored encrypted, and are cut out of every log file.
- The **Permissions** tab shows exactly what is sent to which AI company. With **Only this PC**
  turned on in Settings, nothing leaves your computer (this needs a model that runs locally, such as
  Ollama).

## Which AI models it uses

Jarvis does not come with a fixed list of models. When you add a key, it asks the provider what your
key can use and fills five roles from that list. On the **Models** tab every model is a card that
shows what it can do: see the screen, hear you, which reasoning levels it takes, Fast mode, the
open connection, caching, its price, and how quickly it answered on your PC. Pick a card for a role
and Jarvis changes every request to fit that model:

- **Reasoning.** Newer models (GPT-5 and GPT-6, Claude with effort levels, Gemini 2.5 and later)
  have a reasoning setting, and the card lets you choose the level. Older ones such as GPT-4.1 and
  GPT-4o have none, so Jarvis sends none and the card says so.
- **Fast mode and the connection.** These appear only on OpenAI models that take them.
- **Caching.** Jarvis's fixed instructions are cached wherever the provider allows it.
- **Learning.** If a model refuses a setting, Jarvis remembers that and stops offering it.

| Role | Job | Default with an OpenAI key |
|---|---|---|
| Acts | looks at the screen and decides each step | `gpt-6.1-terra` |
| Backup | takes over if the first model fails | `gpt-6.2-sol` |
| Checks | double-checks that a task is really finished, and rates risky steps | `gpt-5.4-nano` |
| Live model | hears you and watches the screen in one open session, and acts (see below) | `gpt-live-1.2` |
| Speaks | reads answers aloud, only if you turn on **Speak replies** (off by default: answers are text) | `gpt-4o-mini-tts` |

**How Jarvis works: one live stream.** Like Skydive, Jarvis keeps one session open with the live
model and runs three streams through it at the same time:

- **Your screen** goes in as frames whenever it changes, at most about twice a second. Only the
  newest three stay in the conversation, so a long session costs no more per answer than a short one.
- **Your voice** streams in continuously while the microphone is on.
- **The model's actions** come out whenever it decides to act. Each command runs the moment its
  line arrives, without waiting for the rest of the reply.

Spoken and typed requests go into the same session, and you can keep talking while it works. A
small checker model looks at the screen before any task counts as done.

| Live model card | How it acts | Same 8 spoken tasks on each (Calculator, Google, Settings) |
|---|---|---|
| Live (`gpt-live-1.2`, `-1.1`), the default | hears you, then hands the work and the frames to the **Acts** model | first command 1.37 s, whole task 7.8 s (medians), $0.07 for all 8, answers right in 7 of 8 |
| Realtime (`gpt-realtime-2.1`, `-2`, `-mini`) | hears you and sees the screen itself | first command 1.25 s, whole task 13.1 s, $0.86 for all 8; three tasks came back with no answer |

Over 20 spoken tasks on the installed build (GPT-Live with gpt-6-luna), your words showed 0.95 s
after you stopped, the first command ran at 1.47 s and a task took 12.4 s (medians). Typed, over
20 other tasks, the first command ran at 2.0 s and a task took 12.6 s.

All times are from test runs with a synthetic voice in a quiet room, measured from the end
of the recording. Only when none of your keys offers a live model (an Anthropic- or Gemini-only
key, or **Only this PC**) does Jarvis fall back to the older loop: one screenshot and one request
per step, with speech turned into words first.

Keys from Anthropic, Google Gemini, OpenRouter, Groq, xAI, Mistral and DeepSeek work too, as do
models running on your own PC through Ollama or LM Studio. Without a voice model, Jarvis uses the
voices and speech recognition built into Windows.

## How fast it is

Measured on the development PC: 24 everyday tasks in Calculator, a text box, a folder and Windows
settings, with every result checked afterwards. All 24 were done correctly.

| Kind of task | Time from pressing Enter to finished |
|---|---|
| a typical task | 1.4 seconds |
| a task that needs to read something first, then answer | 1.8 seconds |
| simple commands ("volume up", "maximise Chrome") and saved routines | 0.3 seconds |

What makes it fast: the AI's answer is carried out line by line while it is still being written,
the connection to OpenAI stays open between steps, and common commands skip the AI entirely.
The details and the speed ideas that were tried and rejected are in
[desktop/README.md](desktop/README.md#how-it-is-fast).

## How complete it is

The feature plan has 172 features, gathered from studying similar assistants (the plan itself is a
local working document and is not in the repository). An audit of the code on 19 December
2026 found:

| Result | Features |
|---|---|
| done | 153 |
| partly done | 11 |
| missing | 3 |
| does not apply to this design | 5 |

That is **94.9% complete** (counting a partly done feature as half). The row-by-row evidence is in
[FEATURE_STATUS.md](FEATURE_STATUS.md).

The 3 missing features:
- **Using an AI company's own "computer use" tool.** Jarvis uses its own command language with every
  provider instead; the OpenAI key tested has no computer-use model.
- **Signing in with another app's account instead of an API key.** The providers do not allow other
  apps to reuse those sign-ins.
- **Automatic tests that run without a real screen.** Jarvis is tested by running it for real on
  real tasks instead (`desktop/bench/bench.py`).

The 11 partly done features have something missing: for example, the code sandbox cannot block network access, and the program is not
code-signed because that needs a paid certificate.

## What it is built with

| Part | Version |
|---|---|
| Language | Rust 1.100.0 |
| Window | Microsoft Edge WebView2 (159.0.4402.55 tested), through `wry` 0.50.5 and `tao` 0.32.8 |
| Windows access | `windows` crate 0.61.3: UI Automation, input, screen capture, text recognition, speech, sound, tray |
| Networking | `tokio` 1.54.2, `axum` 0.8.9, `reqwest` 0.12.28 with `rustls` 0.23.49, `tokio-tungstenite` 0.26.2 |
| AI connections | OpenAI Responses API over WebSocket, OpenAI Realtime API, Anthropic Messages API, Gemini API |
| Other agents | Model Context Protocol (MCP) 2025-06-18, so tools like Claude Code can give Jarvis tasks |

The full list of versions is in [desktop/README.md](desktop/README.md#what-it-is-built-with), and
every release includes `sbom.cdx.json`, a file listing all 419 components and their licences.

---

## The browser version

This is the earlier version of Jarvis. It runs in your web browser and is built around a live voice
conversation: you talk, it answers out loud and uses tools while it talks. It has the same safety
rules and most of the same features as Jarvis.exe (history, routines, a task queue, a checker model,
reading text on screen, MCP).

It is made of three parts that talk to each other:

```
your browser (frontend/)  →  gateway (backend/, Go)  →  AI service (ai/, Python)  →  OpenAI
```

- **frontend/**: the web page: microphone, speaker, setup screen, model choice, history.
- **backend/**: a small Go program. It is the only part your browser talks to. It checks every
  message, starts and stops the AI service, and provides the emergency stop keys.
- **ai/**: the Python program that holds the voice conversation, runs the tools and applies the
  safety rules.

### Run it

You need Python 3.11 or newer, Go 1.24 or newer, and `OPENAI_API_KEY` set in your environment or in
a `.env` file in this folder.

```
pip install -e ai[windows-ui]      # once
.\start.ps1                        # builds and starts everything, then opens http://127.0.0.1:8765
.\stop.ps1                         # stops everything
```

`.\start.ps1 -NoWindowsUi` starts it without the ability to click and type in other windows.

Running code for you needs Docker Desktop (it runs the code in a sealed container). Without Docker,
the code feature is simply off.

### What it can do

- Open apps by name, open web pages, switch between and arrange windows.
- Read and write files, copy, move and recycle them. Windows and program folders are always off limits.
- Change the volume, read and set the clipboard, list running programs, describe the PC.
- Click, type and press keys in other windows, and read the text on screen.
- Run Python in a sealed Docker container, and hand bigger jobs to helper agents.
- Remember your requests (History), repeat saved ones without AI (Routines), keep notes per program,
  run requests one after another (Queue), and pick up a request that was cut off (Resume).

### Stop it

| How | What stops |
|---|---|
| say or type "stop", "cancel that" or "never mind", the Stop button, or Ctrl+Alt+X | the current request; Jarvis stays open |
| the red KILL button, Ctrl+Alt+K, or Ctrl+C in the terminal | everything, immediately |

### Permissions

As in Jarvis.exe, you choose once at first start and are never asked again:

| Choice | Covers |
|---|---|
| Consequential actions | sending, deleting, closing windows, overwriting files, installing |
| Shell commands | running PowerShell commands |
| Sandboxed code | running code in Docker |
| Screen reading | reading text on screen, clicking by visible label, reading the clipboard |

Use **Run setup again** to change them. Everything Jarvis does is recorded in `jarvis_audit.log`;
what you type is recorded only as a length, and API keys never appear in any log.

### Models

The voice model is picked from what your OpenAI key can use (`gpt-realtime-2.1` first). Typed
requests and routines run on a text model (`gpt-5.5` on the test key), and the checker uses the
smallest model available (`gpt-5.4-nano`). You can change all of them in the **Models** panel.

### Built with

| Part | Version |
|---|---|
| gateway (`backend/`) | Go 1.24.1, `github.com/coder/websocket` v1.8.15 |
| AI service (`ai/`) | Python 3.11, `websockets` 15.0.1, `httpx` 0.28.1 |
| reading the screen (optional) | `pywin32` 310, `Pillow` 12.1.0, `pytesseract` 0.3.13, Windows' built-in text recognition |
| web page (`frontend/`) | plain JavaScript, no build step |
| code sandbox (optional) | Docker Desktop with the `python:3.12-slim` image |

### Settings you can change with environment variables

`JARVIS_PORT`, `JARVIS_AI_PORT`, `JARVIS_PYTHON`, `JARVIS_VOICE_MODEL`, `JARVIS_BACKEND_MODEL`,
`JARVIS_CODE_MODEL`, `JARVIS_CHECKER_MODEL`, `JARVIS_VOICE` (default `marin`), `JARVIS_STATE_DIR`,
`JARVIS_WORKSPACE`, `JARVIS_SANDBOX_IMAGE`, `JARVIS_DOCKER_CONTEXT`, `JARVIS_NO_BROWSER`,
`JARVIS_WINDOWS_UI_CONTROL` (`0` turns off clicking and typing in other windows),
`JARVIS_GATEWAY_LOG`, `JARVIS_AI_LOG`.

### Known limits

- Typed requests are a separate conversation from the spoken one.
- A spoken "then …" is not queued, because the voice model has already heard it.
- Asking for a window by a name that is not open can bring a similarly named window forward.
- Running code needs Docker.

---

## Folders in this repository

| Folder or file | What is in it |
|---|---|
| `desktop/` | Jarvis.exe: source code, interface, icon, build and release scripts, speed test |
| `frontend/`, `backend/`, `ai/` | the browser version |
| `start.ps1`, `stop.ps1` | start and stop the browser version |
| `FEATURE_STATUS.md` | which of the 172 features Jarvis.exe has, with the code that does each |

## License

MIT. See [LICENSE](LICENSE).
