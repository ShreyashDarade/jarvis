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
- Simple phrases ("open notepad", "scroll down", "volume up") run with no model call.
- Voice streams to OpenAI's realtime transcription while you speak.

Measured on the development PC with `gpt-6.1-terra`:
- "calculate 64 times 12 and tell me": 2.0 s, one model call.
- Snap a window and list the open windows: 4.9 s.
- Read a file, write a summary, make a folder and move a file: 7.8 s.
- A key is checked and its models listed in about 1 s.
- Final transcript about 0.45 s after you stop talking.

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
