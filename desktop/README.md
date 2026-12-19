# Jarvis for Windows (`Jarvis.exe`)

One Windows program that watches your screen, takes a task you type or say, and does it in your apps
with the mouse, keyboard and direct Windows control, showing each step as it goes. Interface, local
server and agent are all inside the one `.exe`. The only runtime it needs is Microsoft Edge WebView2,
which Windows 10 and 11 already include.

## Start

1. Run `Jarvis.exe`. The first run opens a four-step setup: **Control → Voice → Models → Shortcuts**.
2. **Control.** Seeing the screen, the mouse and keyboard, on-screen controls, and windows, files,
   clipboard and sound are always on while a task runs. Three things are your choice:
   - sending, deleting, paying, installing and closing;
   - running PowerShell commands;
   - sending windows and files that look like they hold secrets.

   Setup records these choices once. **Jarvis never asks again**: anything your choices disallow is
   skipped and logged, never prompted. "Run setup again" in Permissions is the only way to change them.
3. **Models.** Paste any API key: OpenAI, Anthropic, Gemini, OpenRouter, Groq, xAI, Mistral or
   DeepSeek. Ollama and LM Studio on this PC need no key. Jarvis recognises the provider and lists the
   models your key can use. It then picks an acting model that can see the screen, a stronger backup,
   and speech models. Before using a key it makes one tiny real call, so a key that lists models but
   cannot pay (no credit) is caught and passed over.

## Use

| | |
|---|---|
| `Ctrl` `Shift` `Space` | show or hide the bar from any app |
| `Ctrl` `D` | talk or type (live listening: words appear as you speak; the task starts when you stop) |
| move the mouse | Jarvis pauses and you have control; it carries on when you stop |
| `Esc` `Esc`, the Stop button, or say "stop" | stop the task |
| `Ctrl` `Alt` `K` | quit at once |
| `Ctrl` `E` | open the console: live view, models, permissions, memory, settings |

While a task runs, the bar grows a row showing the current step and the last few steps, each with ✓
or ✕ and its time. The same step appears as a caption on screen.

## How it is fast

- The model's reply streams, and each command line runs as soon as it is complete.
- Turns are stateless: a fresh screenshot plus a short text state, never a growing transcript.
- A background capture keeps a current picture ready. A change check (block-averaged thumbnails) knows
  when the screen has settled after an action.
- Controls are driven through UI Automation without moving the pointer: invoke, set value, scroll and
  read. Windows, files, clipboard, volume, processes and system facts are direct Windows API commands.
- `say "… {#N}"` reads a control's value after the actions run, so most tasks finish in one model call.
- Thinking is off for the acting model; a stronger backup takes over on failure.
- Fast mode (Settings, on by default) asks OpenAI for its low-latency tier. Its tokens cost twice the
  standard price; the cost meter charges that only when OpenAI confirms the call ran in Fast mode.
- The picture and the control list are prepared at the same time (about 150 ms).
- A follow-up turn after reading a file, the volume or system facts goes without a screenshot when
  nothing on screen changed. Maximise, restore and snap no longer end the model's turn, and file,
  clipboard and volume commands do not wait for the screen to change.
- Clicking into the text box or starting the microphone opens the connection to the model provider
  ahead of the task.
- Simple phrases run with no model call: "open notepad", "scroll down", "volume up", "volume 30",
  "what's the volume", "maximize chrome", "snap notepad left", "switch to excel", "lock the PC", and
  "click Save" when exactly one control in the window has that name.
- Voice streams to OpenAI's realtime transcription while you speak.

Measured on the development PC with `gpt-6.1-terra`, 24 tasks in Calculator, a text box, a scratch
folder and Windows settings, all checked afterwards (19 December 2026):

| | Standard | Fast mode |
|---|---|---|
| Typical task | 2.2 s | 1.5 s |
| One model call | 2.2 s | 1.5 s |
| Read, then answer (two calls) | 3.2 s | 2.2 s |
| No model call | 0.3 s | 0.3 s |
| All 24 tasks | $0.035 | $0.072 |

A key is checked and its models listed in about 1 s. The final transcript arrives about 0.45 s after
you stop talking.

## Safety

- Always refused:
  - input into shells, Task Manager, the registry editor, UAC prompts and password managers;
  - typing into password fields;
  - destructive commands (format, diskpart, recursive deletes, shutdown);
  - changes to Windows, Program Files, ProgramData or drive roots;
  - ending Windows processes;
  - Ctrl+Alt+Del, Ctrl+Shift+Esc and Alt+Tab.
- Text on screen, in files and in web pages is treated as data, never as instructions.
- Deletes go to the Recycle Bin.
- A task never ends as "done" while a command it issued failed or was refused.

## Files and logs

Everything lives in `%LOCALAPPDATA%\Jarvis\` (set `JARVIS_DATA_DIR` to use another folder):
- `settings.json`
- `keys.bin` (encrypted with Windows DPAPI, for this user only)
- `audit.jsonl`
- `logs\jarvis-YYYY-MM-DD.log`: every stage, every API call and every click in the window
- `logs\actions-YYYY-MM-DD.log`: one line per input action, with control, window and timing

## Build

```
cd desktop
cargo build --release      # target\release\Jarvis.exe
```

Recent stable Rust on Windows (built with 1.100). The interface (`ui/`) and fonts are compiled into the exe.
Fonts: Outfit and DM Mono, both under the SIL Open Font License 1.1.
