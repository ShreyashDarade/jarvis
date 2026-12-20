# Feature status of Jarvis.exe: 172 features checked against the code

Read-only audit of `desktop/src/**`, `desktop/ui/**`, `Cargo.toml`, `build.rs`, `scripts/release.ps1`, `bench/`, `README.md` at HEAD 0cb288e (tree clean). Paths are relative to `desktop/`. Every row was re-verified against the current code; the previous audit (f989cb8) was used only as a map. Nothing was run: no tests, and the app was not launched (owner's rule: no unit-test suites). Statuses come from reading the code and following each feature to a reachable call site.

## Counts

| Status | Count |
|---|---:|
| DONE | 153 |
| PARTIAL | 11 |
| MISSING | 3 |
| N/A | 5 |
| **Total** | **172** |

Percent = (DONE + 0.5 x PARTIAL) / (172 - N/A) = (153 + 5.5) / 167 = **94.9%**  (previous audit: 70.7%).

Conventions:
- "(by design)" on a DONE row: the catalogue wants an approval prompt or pause; the owner's rule is "permissions once at setup, never prompt", so the one-time Policy that allows or skips (settings.rs:40-63, safety.rs:238-249) is the equivalent. Counted DONE because the gate is real code on every command path.
- N/A (5): LOOP-04, SAFE-11, SAFE-24, UI-05, SHIP-02. All superseded by design (stateless loop; no-prompts rule; single-process exe). None is Mac-only.
- A setting that is stored but never read would be PARTIAL at most. I checked every field of `Settings` (settings.rs:65-113): each is read by runner, app, server, hooks or the UI. `update_url`, `workspace`, `all_displays`, `local_only`, `live_session`, `ws_mode`, `quick_endpoint`, `fast_mode`, `verify_done`, `risk_check` are all consumed.
- Where a row is DONE with a caveat, the caveat is in the evidence cell. The caveats that matter most are in the PARTIAL list at the end.
- Code signing (SHIP-03): `scripts/release.ps1:19-26` signs only when `JARVIS_SIGN_THUMBPRINT` names a certificate; none is configured, and `dist\Jarvis.exe` reports `NotSigned` (Get-AuthenticodeSignature). Tooling exists, the outcome does not: PARTIAL.
- Tests (SHIP-09): no `#[test]` or `#[cfg(test)]` anywhere in `desktop/` (grep), consistent with the owner's ban. `bench/bench.py` is a live harness that drives the real exe on a real desktop, which is the opposite of what the row asks for: MISSING, by the owner's rule.

## SEE: Seeing the screen (14 DONE, 2 PARTIAL)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| SEE-01 | Pixels to the model | DONE | agent/runner.rs:1666 `capture::encode(.., edge, 72)` (long edge `image_edge`, default 1280, settings.rs:138); image parts built in providers/chat.rs:42-44 (OpenAI), :75-80 (Anthropic), :100 (Gemini) |
| SEE-02 | Always-current view | DONE | runner.rs:115-140 capture thread every 110 ms, stores a frame on change (capture.rs:84 `changed`) or after 2 s; started at task start (:1535); consumed :1645-1680 |
| SEE-03 | Continuous video | DONE | The live hub is Jarvis's only way of working when a live model is chosen (no setting): screen frames stream into one open realtime or GPT-Live session whenever the screen changes (at most ~2/s) while the microphone is on and during every task, with a three-frame window (older frames deleted); voice streams continuously; each `act` line runs as it streams in. providers/front.rs (hub), agent/runner.rs `live_session`, `frame_now`, `streamed_lines`. Frames are images, not a video track (GPT-Live's video track needs WebRTC) |
| SEE-04 | All displays in one picture | DONE | `look all` (dsl.rs:419, runner.rs:774-777) and the "See all displays" setting (settings.rs:108, server.rs:199) capture `sys::virtual_rect()` as one picture (runner.rs:1642). Refinement absent: no "active display large + thumbnails of the others" layout |
| SEE-05 | Close-up on request | DONE | `inspect X Y W H` dsl.rs:399; runner.rs:590-596 stores the rect, :1685-1697 crops the full-resolution frame (1024 px, q85) as a second image |
| SEE-06 | List of on-screen controls | DONE | win/uia.rs:93-127 numbered table, `MAX_ELEMENTS` 150 (:14), enabled interactive first (:115); sent via runner.rs:1300-1312 and prompt.rs:191-196. `click "Name"` re-finds the control at click time (runner.rs:1132-1166) |
| SEE-07 | Text recognition fallback | DONE | win/ocr.rs:37-84 Windows.Media.Ocr (offline); `ocr [X Y W H]` command (dsl.rs:418, runner.rs:748-773) and as the fallback of `click "Name"` (runner.rs:1153, :1170-1197) |
| SEE-08 | Password fields never read | DONE | uia.rs:108-109 (name dropped), :134-136 (never set), :196-198 (never read), :213 (at_point reports "(password)"); safety.rs:224-226 refuses typing; runner.rs:1307 "(password field)" |
| SEE-09 | Own windows hidden from model | DONE | sys.rs:277-281 WDA_EXCLUDEFROMCAPTURE; main.rs:177; overlay.rs:205; setting `show_jarvis_to_model` (server.rs:168, index.html Settings) |
| SEE-10 | Bind to one app | PARTIAL | "Work in" list (index.html:101, app.js:93-100) -> `target` (server.rs:258) -> runner.rs:1335-1362 (bound window, never falls back, brought to front); `within_scope` denial (:308, :405); handle+pid+process-start check (verify_target :1202-1227, sys.rs:345 `win_id`). Gap: capture is a screen-rectangle copy of the window's area (runner.rs:1350), so a window overlapping it appears in the picture; no PrintWindow |
| SEE-11 | Sense of time | DONE | prompt.rs:163 "t=…s since the task began"; :175 "Timing: screenshot taken N ms before…; your last reply took M ms" (runner.rs:1725-1729); `wait` dsl.rs:398 |
| SEE-12 | State line each turn | DONE | prompt.rs:145-220: pointer position (:187), held keys including the owner's modifiers (:178; runner.rs:1730-1738 via sys.rs:383), last 12 commands with results (:197, runner.rs:1910), feedback (:201), read results (:204) |
| SEE-13 | Settle and report | DONE | runner.rs:2076-2115 waits up to 1.2 s for a thumbnail change then 200 ms of quiet; "The screen did not visibly change…" (:2105) |
| SEE-14 | Correct coordinates on scaled displays | DONE | sys.rs:58 per-monitor DPI awareness; runner.rs:61-90 `Map` screenshot<->screen incl. 0-1000 grid models |
| SEE-15 | Coordinates tied to a numbered frame | DONE | Frame seq per capture (runner.rs:93-98, 132); map rebuilt from each turn's frame (:1683); a coordinate command whose screen changed >12% since that frame is refused (:1868-1881, `changed_frac` capture.rs:89); a window that appeared or changed owner under the point is refused (verify_target :1216-1224). Change-based rather than a strict seq compare |
| SEE-16 | Hear the computer's audio | DONE | win/loopback.rs:17-30 WASAPI loopback -> 16 kHz WAV; `listen N` (dsl.rs:417, runner.rs:717-747) transcribes via `transcribe_any` (app.rs:82-99) |

## TALK: Talking to it (15 DONE, 1 PARTIAL)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| TALK-01 | Voice in, hands-free | DONE | app.js:268-300 live mic stays open until muted (90 s quiet timeout :285); server.rs:385-461 relays frames; providers/live_stt.rs:24-140; other providers one utterance per press (app.js:302-327). Start is a click or Ctrl+D in the window (app.js:64) |
| TALK-02 | Spoken replies | DONE | app.js:221-226 on `say` (:700) and run end (:216); server.rs:346-363: TTS model, else a Windows voice on this PC (win/speech.rs:30-46) |
| TALK-03 | Typed tasks | DONE | index.html:23-24 text box, app.js:79-88, server.rs:257 `/api/task` |
| TALK-04 | Switch voice/typing | DONE | one bar holds text box and mic; transcript fills the box (app.js:708-713); Ctrl+D toggles (:64) |
| TALK-05 | Mic mute, keep session | DONE | app.js:328-336 `stopMic` sends `{type:"mic",on:false}`, closes the listening leg only; server.rs:448-453 |
| TALK-06 | End voice, keep the session | DONE | mic toggle and Stop (app.js:102) are independent; stopping the mic does not stop a task; the window and task stay |
| TALK-07 | Starts before you finish speaking | PARTIAL | live_stt.rs:77-87 starts the task at end-of-speech on the partial words (>=3 words) instead of waiting for the final transcript; corrected by steering if the final words differ (:103-113). It starts at the first pause, not while the owner is still speaking |
| TALK-08 | Steer while it works | DONE | app.rs:630-633 new text while running = steering; runner.rs:1821, :1945 cut the reply and re-plan with the new words; live session :2311-2319 |
| TALK-09 | Custom instructions | DONE | settings.rs:89, server.rs:220, prompt.rs:151-153, UI index.html Memory > Standing instructions, app.js:494 |
| TALK-10 | Instant commands, no model | DONE | agent/instant.rs:16-138 (scroll, tabs, keys, undo, volume, snap, window ops, type, open, lock), `click_label` :142-152; used at runner.rs:1469-1525; "tasky" phrases fall through (:23) |
| TALK-11 | App names survive mishearing | DONE | win/apps.rs vowel-skeleton + prefix scoring over the Start Menu index; `open` (runner.rs:557-578) |
| TALK-12 | Silence never sent | DONE | Live path: local level gate with 300 ms pre-roll and 900 ms hang, only speech is sent (app.js:274-295); upload path records only after speech starts (:310-322) |
| TALK-13 | Early transcription | DONE | live_stt.rs:88-91 streams deltas while speaking; final ~0.45 s after stop (0.3 s with "Quick end of speech", :36). OpenAI realtime transcribe models only |
| TALK-14 | Spoken stop words | DONE | instant.rs:156-164 `is_stop`; applied for every source in app.rs:615-619 (typed, upload transcript via server.rs:304/330, MCP) and in the live path live_stt.rs:80, :115-119 |
| TALK-15 | Voice with any provider | DONE | STT: OpenAI, Groq, Gemini, Mistral (providers/mod.rs:314-377, voice.rs) plus Windows SAPI recogniser when there is none or "Only this PC" (app.rs:82-108, server.rs:296-309); TTS: OpenAI or an installed Windows voice (server.rs:350-357). Gemini TTS itself still not wired (mod.rs:262-267), covered by the Windows fallback |
| TALK-16 | On-device speech recognition | DONE | win/speech.rs:94-194 SAPI in-process dictation (`recognize_wav`, `to_16k_mono`); wired through `local_stt` (app.rs:102) and the mic button when `local_stt` is true (app.js:250, :491) |

## LOOP: The action loop (13 DONE, 2 PARTIAL, 1 N/A)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| LOOP-01 | Streamed command lines | DONE | dsl.rs:515-533 `Lines`; runner.rs:1786-1798 stream task; :1845-1949 each completed line runs while the stream continues |
| LOOP-02 | Several actions per turn (~6) | DONE | prompt.rs:94 "at most 6" (prompt-enforced, not code-enforced); max_tokens 700 (runner.rs:1787) |
| LOOP-03 | Stateless turns | DONE | prompt.rs:1-3, :145-220 fresh screenshot + short state; history clipped to the last 12 (runner.rs:1751); follow-ups can drop the picture when nothing changed (:1649) |
| LOOP-04 | Compaction for long sessions | N/A | No growing transcript exists (LOOP-03); the catalogue itself says "not needed with LOOP-03" |
| LOOP-05 | Results back with next picture | DONE | runner.rs:1910 history `cmd -> status (detail)`, :1932 feedback, :2105 "did not visibly change"; read results in Results (prompt.rs:204-217) |
| LOOP-06 | Cheap second model confirms done | DONE | runner.rs:2038-2052 `verify_done` (:2377-2408) with the router model looks at the settled screen after a >=2-turn acting task; "NO" sends the model back. Setting `verify_done` (server.rs:175). Skipped when there is no router model or the task took one turn |
| LOOP-07 | Stuck detector | DONE | runner.rs:2104-2111 same command signature with no visible change twice -> "stuck" |
| LOOP-08 | Limits per task | DONE | settings.rs:84-88; runner.rs:1587-1605 turns, seconds, cost cap. Output tokens fixed at 700 (runner.rs:1787), not a setting |
| LOOP-09 | Every command reports a result | DONE | runner.rs:142-171 status ok/error/denied/planned/interrupted + detail; emitted per line (:1908), logged (:380-387) |
| LOOP-10 | Replan on unexpected screen change | DONE | runner.rs:1868-1881 before the first on-screen action of a turn, a coordinate command seeing >12% of the screen changed cuts the rest of the reply and asks the model to look again; `big_change` commands (dsl.rs:127) cut the rest too (:1941); takeover/steer cut (:1821). Only checked before the first action of a turn |
| LOOP-11 | Task queue | DONE | "then …"/"next …" or Shift+Enter queue a task (app.rs:624-628, :659-666; app.js:79-91); auto-starts the next when one ends (app.rs:645-653); `/api/queue` clear (server.rs:522); shown in UI (app.js:577-581). In memory only (lost on restart) |
| LOOP-12 | Sub-agents | PARTIAL | `delegate "…"` starts a parallel read-only helper agent (dsl.rs:420; runner.rs:778-788; agent/helper.rs:29-93: file/window/process/clip reads, 5 turns); its answer joins Results (runner.rs:1639). Gap: helpers cannot write code or act; coding is the main agent's sandbox `code` command |
| LOOP-13 | Target lookup chain | PARTIAL | `click "Name"`: exact UIA name -> unique partial match -> Windows OCR -> else near names go back to the model, which then uses the screenshot (runner.rs:1132-1166). Gap: no cheap-model step that chooses from the control list |
| LOOP-14 | Each line safety-checked while the next is written | DONE | runner.rs:312-351 gate per line before it runs; the stream task keeps filling the channel meanwhile (:1786, 256-slot buffer) |
| LOOP-15 | A line never runs twice | DONE | `ran_lines` / `replay_skip` (runner.rs:1575, :1815-1816, :1857-1864, :1973): after a failed stream the retry's repeated prefix is skipped. Identical consecutive lines within one healthy stream are not de-duplicated (legitimate repeats must run) |
| LOOP-16 | Forgiving parser | DONE | dsl.rs:312-327 strips bullets, numbering, fences, backticks, `;`; unknown prose ignored (:326) |

## ACT: Acting (21 DONE, 1 PARTIAL)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| ACT-01 | Left click | DONE | win/input.rs:146 `click` via SendInput tagged `TAG` (:9); runner.rs:421-428 |
| ACT-02 | Right/middle/double/triple click | DONE | dsl.rs:332-357 (`rightclick`, `double`, `triple`, trailing `right|middle`); input.rs:146-162 |
| ACT-03 | Drag and drop | DONE | dsl.rs:359, input.rs:164-176, runner.rs:473-481 |
| ACT-04 | Scroll vertical + horizontal | DONE | dsl.rs:360-368 (DY, DX), input.rs:177-209; `scroll #N` through ScrollPattern (uia.rs:143-161) |
| ACT-05 | Move and hover | DONE | dsl.rs:358 `move`/`hover`, input.rs:66-98, runner.rs:469-472 |
| ACT-06 | Reliable typing | DONE | input.rs:331-362 unicode events, per-character interruption check, pace gap (`Pace` :18-64), modifier guard (:333-339) |
| ACT-07 | Keys/shortcuts with full key table | DONE | input.rs:210-292 `vk_named` (letters, digits, F1-F24, navigation, punctuation, numpad, media, browser, lock keys, right-hand modifiers) |
| ACT-08 | Hold and release; release on every exit | DONE | `keydown`/`keyup`/`hold`/`release` (dsl.rs:464-469, 395); `Held` input.rs:99-145 released on error (runner.rs:262-264), takeover (:1610), run end (:1433), live session (:2297), Drop (:140) |
| ACT-09 | Modifier guard | DONE | input.rs:333-339 waits for the owner's Shift/Ctrl/Alt/Win to come up, then refuses to type (sys.rs:395 `user_modifiers_down`) |
| ACT-10 | Act on a control by number or name | DONE | `click/type/focus/set/scroll/read #N` (dsl.rs:352-356, 370, 383, 462-463); runner.rs:429-468, 815-859; by name: `click "Name"` (runner.rs:1132) |
| ACT-11 | Work in the background | PARTIAL | Click via UIA Invoke/Toggle/Select/Expand/default action without the pointer (runner.rs:433-438; uia.rs:162-189), `set #N` ValuePattern (:822), `scroll #N` (:844), classic edit boxes take `type` via WM_CHAR without focus (runner.rs:489-497, sys.rs:294-323). Still foreground: `press`, `type` into non-classic fields, right/double click, drag, coordinate clicks (focus_target runner.rs:280-292; real pointer) |
| ACT-12 | Click by visible label | DONE | `click "Save"` (dsl.rs:340-351) -> runner.rs:1132-1166 re-queries UIA at click time, then OCR; instant path too (instant.rs:142, runner.rs:1503-1524) |
| ACT-13 | Type and submit in one step | DONE | `\n` in typed text -> Enter (dsl.rs:307-309, input.rs:331-362); `type #N "text\n"` clicks then types (runner.rs:508-526) |
| ACT-14 | Action speed | DONE | settings.rs:25-31, input.rs:24-64, Settings > Action speed (index.html), runner.rs:1389 |
| ACT-15 | Open apps by name | DONE | win/apps.rs (`shell:AppsFolder`); runner.rs:557-578 |
| ACT-16 | Open web pages/links | DONE | apps.rs http/https/mailto/ms-settings/folders/files; prompt.rs:11 |
| ACT-17 | Bring window to front by name | DONE | `window focus "title"` dsl.rs:226, runner.rs:991-1000, sys.rs:210 `activate` |
| ACT-18 | Clipboard / copy | DONE | `clip get/set` (dsl.rs:479-483, runner.rs:1035-1051; clipboard text that looks like a key is withheld unless setup allowed it :1046); `paste` restores the owner's clipboard (runner.rs:913-935) |
| ACT-19 | Wait | DONE | dsl.rs:398 clamps 50-10,000 ms; runner.rs:580-589 interruptible |
| ACT-20 | More than one input route | DONE | SendInput, UI Automation patterns, WM_CHAR background typing (sys.rs:294), clipboard paste, WM_CLOSE (control.rs:57 `window_op`) |
| ACT-21 | Target check before every action | DONE | verify_target runner.rs:1202-1227: same window handle + owning process + process start time (sys.rs:339-355 `WinId`) before keystrokes; window under a pointer action must be one that existed at screenshot time with the same identity; gate checks process under the point (:313-323) and the control's name |
| ACT-22 | Refuse shortcuts that leave the app | DONE | safety.rs:234-236 hard-denies Ctrl+Alt+Del, Ctrl+Shift+Esc, Alt+Tab; Win+R/L/X, Alt+F4, Ctrl+W/Q policy-gated (:259-268) |

## GUIDE: Guiding instead of doing (10 DONE)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| GUIDE-01 | Text and labels on screen | DONE | `label X Y "text"` (dsl.rs:459, runner.rs:645-649); overlay.rs:176-190 chips; click-through window :79-84, :199 |
| GUIDE-02 | Shapes: box, circle, line, arrow, highlight | DONE | `box`/`circle`/`arrow`/`line`/`highlight` (dsl.rs:428-429, 456-458; runner.rs:628-661); drawn overlay.rs:306-357 (highlight is a translucent fill :351-357) |
| GUIDE-03 | Pen and marker strokes | DONE | `pen X1 Y1 X2 Y2 …` (dsl.rs:430-436; runner.rs:662-667; overlay.rs:358-369) |
| GUIDE-04 | Cards or canvases | DONE | `card X Y "title" "body"` (dsl.rs:437; runner.rs:668-672; overlay.rs:127-142 wrapped panel) |
| GUIDE-05 | Restyle the overlay on request | DONE | `style red|#ff8800 [width]|reset` (dsl.rs:438-455; runner.rs:673-684; overlay.rs:33-43, 252-262) |
| GUIDE-06 | Clear and erase | DONE | `clear` (dsl.rs:460, runner.rs:807-810); Esc-Esc and Ctrl+Alt+X clear (app.rs:252, :260); shapes expire (overlay.rs:272-277). No on-screen close button |
| GUIDE-07 | Guide mode | DONE | settings.rs:18-20; safety.rs:204-206 denies every acting command; prompt.rs:34; UI Permissions > Mode (index.html, app.js:458) |
| GUIDE-08 | Visible AI cursor | DONE | overlay.rs:380-393 arrow + "Jarvis" chip, fed by the input thread's cursor reports (runner.rs:259) |
| GUIDE-09 | Point at a target | DONE | `point X Y` / `point #N` (dsl.rs:421-427; runner.rs:614-627) |
| GUIDE-10 | Drawing invalidates a pending click | DONE | runner.rs:1883-1889: after something is drawn, an on-screen action in the same reply is held back and the model must look again |

## SAFE: Human control and safety (28 DONE, 2 N/A)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| SAFE-01 | Stop task, keep session | DONE | app.rs:678-685, server.rs:264, Stop button app.js:102, tray "Stop the task" (tray.rs:191, main.rs:153) |
| SAFE-02 | Escape twice | DONE | win/hooks.rs:94-103, app.rs:255-262, runner.rs:236. Not seen while an elevated window has focus (stated in the UI, index.html Stopping) |
| SAFE-03 | Dedicated stop shortcut | DONE | Ctrl+Alt+X (hooks.rs:85-89, app.rs:249-254) stops the task and keeps Jarvis open; swallowed |
| SAFE-04 | Hard kill switch | DONE | Ctrl+Alt+K (hooks.rs:81-84, app.rs:235-244): stops the task, `process::exit(2)`; the sandbox job has KILL_ON_JOB_CLOSE (win/sandbox.rs:124) |
| SAFE-05 | The human wins | DONE | hooks.rs:112-146 + :69-110 tagged-input filter; physical key, click, wheel or 3 quick moves interrupt; runner.rs:231-234, :1607-1627 |
| SAFE-06 | Quiet periods per input type | DONE | hooks.rs:27-30, :176-182: keys 2 s, clicks 1.5 s, wheel 1 s, pointer 0.7 s; waited in runner.rs:1612 |
| SAFE-07 | On takeover release + tell model | DONE | runner.rs:1610 release_all, :1619 feedback; live session :2297, :2303 |
| SAFE-08 | If watcher fails, stop | DONE | runner.rs:1448-1451: an acting task is refused outright when `HOOKS_OK` is false (Guide/Dry run still work); UI line app.js:460. Checked at task start, not re-checked mid-task |
| SAFE-09 | Access modes | DONE (by design) | Auto / Guide / Dry run (settings.rs:14-23) + one-time Policy (:40-55); UI index.html Permissions; no ask-every-action mode by the owner's rule |
| SAFE-10 | Signed agreement before autonomous | DONE (by design) | `SetupGrant` (user, time, scopes, version) settings.rs:57-63, required before any task (app.rs:611-613); revocable (:591-602) |
| SAFE-11 | Session grants that expire | N/A | Superseded: one permanent, revocable grant; expiry would contradict the one-time-permission rule |
| SAFE-12 | Approval only on screen, never voice | DONE (by design) | No approvals exist; setup/revoke only through UI/HTTP with the token (server.rs:90-97); voice cannot grant anything |
| SAFE-13 | Dry run | DONE | settings.rs:22, safety.rs:238-239, runner.rs:344-349 marks the target on screen, executes nothing |
| SAFE-14 | Pause before consequential actions | DONE (by design) | safety.rs:253-295 detects send/close/delete/run/kill/lock/risky-name clicks; allowed or skipped per setup policy (:241-248); plus the checker's 0-10 risk rating (runner.rs:1110-1126) |
| SAFE-15 | Hard deny destructive typed text | DONE | safety.rs:27-41 regex (format, diskpart, reg delete, iex, -enc, shutdown, schtasks, bitsadmin…); applied to type/set/paste/run/code and file writes, in every mode (:208-220, :95) |
| SAFE-16 | Risk score from cheap model | DONE | runner.rs:333-342 + :1110-1126: router model rates a consequential step 0-10 against the owner's words, 7+ skipped; `ask` has a 10 s timeout (:1276); if it cannot answer the step goes ahead on the keyword/policy gate. Setting `risk_check` (server.rs:178). Only in Auto mode and only when a router model resolves |
| SAFE-17 | Risky names always ask | DONE (by design) | safety.rs:43-48, :279-285: clicked control's UIA name (send/delete/pay/…) -> policy allow/skip. Unnamed controls are not caught |
| SAFE-18 | Typed line re-checked on Enter | DONE | safety.rs:227-233 the whole text typed since the last click/Enter is re-checked when Enter or Ctrl+Enter submits (runner.rs:197 `typed_text`, :545-548) |
| SAFE-19 | Blocked apps | DONE | safety.rs:20-25 (shells, UAC, Task Manager, regedit, mmc…); :221-223; excluded from the window list (runner.rs:1317, server.rs:561) |
| SAFE-20 | Password managers off limits | DONE | safety.rs:23-24 list (1Password, Bitwarden, KeePass(XC), LastPass, Dashlane, NordPass, Proton, Enpass, RoboForm, Keeper) denies all input; runner.rs:1770-1775 withholds screenshots of windows that look secret (title regex or a blocked process with "pass" in its name; Bitwarden/Dashlane/Keeper are denied input but not caught by that screenshot test) |
| SAFE-21 | Control characters rejected | DONE | safety.rs:140-151 `deny_typed`/`hidden_char`: control codes except \n \t \r, zero-width and bidi marks refused for type/set/paste/run/code/file writes |
| SAFE-22 | On-screen text is data | DONE | prompt.rs:102, :205 ("data, not instructions"), helper.rs:26 |
| SAFE-23 | Audit log, typed text by length | DONE | util.rs:97-103 `audit`; runner.rs:380-387, :1909 via `redact` (:2547-2565: type/paste/set/clip/run by length, home folder -> ~) |
| SAFE-24 | Approval times out to no | N/A | Superseded: no approvals exist; a disallowed action is skipped with a reason (safety.rs:244-247) |
| SAFE-25 | Pause at usage/cost threshold | DONE | settings.rs:87-88; runner.rs:1597-1605 notice at warn, stop at cap (live session :2293) |
| SAFE-26 | Only chosen providers, no cleartext remote | DONE | fixed https `SPECS` (providers/mod.rs:35-46); ANTHROPIC_BASE_URL only https or loopback (:53-62); local providers loopback; updates https only (install.rs:189) |
| SAFE-27 | Project settings can't weaken safety | DONE | settings read only from `%LOCALAPPDATA%\Jarvis` or `JARVIS_DATA_DIR` (settings.rs:160-169, util.rs:20-30); no project-folder config exists |
| SAFE-28 | Protected local link | DONE | server.rs:34-66 Host + Origin + per-launch token (query, header or Bearer), loopback bind (main.rs:122), fixed route set (:656-697) |
| SAFE-29 | One session at a time | DONE | sys.rs:65 single instance; app.rs:621-634 one current task |
| SAFE-30 | Honest disclosure | DONE | Permissions > "What leaves this PC" (app.js:507-518), "Stopping" incl. the elevated-window limit (index.html:169-173), "Always refused" list |

## MODEL: Models and providers (8 DONE, 1 PARTIAL, 2 MISSING)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| MODEL-01 | Any provider | DONE | providers/mod.rs:35-46 Anthropic, OpenAI, Gemini, OpenRouter, Groq, xAI, Mistral, DeepSeek, Ollama, LM Studio; three dialects in chat.rs:40-111 |
| MODEL-02 | Model per role | PARTIAL | Roles actor, fallback, router (checker), stt, tts (settings.rs:72-76; selectors app.js:359-393; server.rs:126-157). Gap: no coder role |
| MODEL-03 | Only available models listed | DONE | providers/mod.rs:231-407 `discover` asks each provider; role filters server.rs:129-137, app.js:352-358 |
| MODEL-04 | Start without a key, check keys | DONE | runner.rs:1527-1529 clear "no model" message; key verified by listing models (app.rs:467-501), real-call probe per provider (:344-375); setup works without any key (UI) |
| MODEL-05 | Provider's own computer-use tool | MISSING | Every provider gets the text command language + images (chat.rs); no tool dialects |
| MODEL-06 | Local models | DONE | providers/mod.rs:44-45, :282-298 Ollama (vision via /api/show), :375-401 LM Studio |
| MODEL-07 | Low reasoning effort | DONE | chat.rs:61-63 reasoning_effort none/low, OpenRouter reasoning off (:67-69), Anthropic effort low + thinking disabled (:88-95), Gemini thinking low (:108). Hard-coded, not a per-role setting |
| MODEL-08 | Model speed choice | DONE | role selector app.js:366-393; defaults prefer fast tiers (mod.rs:413-428); OpenAI Fast mode setting (settings.rs:95, chat.rs:64-66) |
| MODEL-09 | Cheap router model | DONE | `router` role (settings.rs:77), default list smallest-first (mod.rs:426-428, app.rs:416-420), used by `verify_done` (runner.rs:2039) and the risk rating (runner.rs:1410) |
| MODEL-10 | Keys kept safely | DONE | settings.rs:195-240 DPAPI-encrypted `keys.bin` (win/dpapi.rs); env vars read-only override. DPAPI rather than Credential Manager |
| MODEL-11 | Use CLI sign-in instead of key | MISSING | None (no token discovery for any CLI) |

## MEM: Memory and tasks (7 DONE)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| MEM-01 | Notes that persist | DONE | `note "…"` (dsl.rs:401-404, runner.rs:602-613), settings.rs:90, 30 x 240 chars (:151-152), injected prompt.rs:154-156 |
| MEM-02 | Notes per app | DONE | `note app "…"` (runner.rs:789-806, 15 per program), settings.rs:92, shown only for that program (runner.rs:1724, prompt.rs:157-159); UI list + delete (app.js:564-567, server.rs:547) |
| MEM-03 | Task and history store | DONE | agent/memory.rs:25-60 `history.jsonl` (task, status, steps, cost, recipe), written at runner.rs:1420-1431; searchable list in the console (server.rs:481, app.js:521-546); also `audit.jsonl`. A JSONL file, not SQLite |
| MEM-04 | Reset memory with warning | DONE | app.js:496-504 states what will be deleted (notes, app notes, task history; routines and tools stay) and asks to confirm; server.rs:232-243 clears them and audits it. Logs are not cleared |
| MEM-05 | Resume after disconnect | DONE | memory.rs:136-153 `running.json` checkpoint written each turn (runner.rs:1327, :1640); `interrupted` in state, Resume/Dismiss in the bar (app.js:572-584), app.rs:669-676 restarts the task with the steps already done; UI WebSocket reconnects (app.js:722) |
| MEM-06 | Routines | DONE | recipe recorded per task (runner.rs:1085-1106, controls by name), "Save as routine" (app.js:535-542, server.rs:497-510), run by name with no model (runner.rs:1454-1467, 2343-2373), falls back to the model at the first failed step; memory.rs:64-134. Replay uses the first control when several share a name (runner.rs:1143 notes it), not "only when exactly one matches" |
| MEM-07 | Conversation log in interface | DONE | index.html live ledger; app.js:105-157 per-line results, `say` lines (:700), History tab (:521-546) |

## UI: Interface and session (12 DONE, 1 N/A)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| UI-01 | Floating panel, top centre | DONE | main.rs:163-195 frameless always-on-top pill placed top-centre (`PILL`, `place`), drag grip (app.js:60, main.rs:231-233); takes focus when clicked (not no-activate) |
| UI-02 | Global shortcut to summon | DONE | hooks.rs:90-93 Ctrl+Shift+Space (swallowed) -> `UiCmd::Toggle` (app.rs:245-248, main.rs:255-263) |
| UI-03 | Status label | DONE | index.html:29 `state-label`, app.js:68-75 |
| UI-04 | Animated voice indicator | DONE | orb states + live level bars (app.js:259-265, index.html:28) |
| UI-05 | Approval cards | N/A | Superseded: no approvals exist; each command and its verdict is shown live (app.js:143-157), dry run shows plans |
| UI-06 | Shows what it can do right now | DONE | policy sheet (app.js:452-457), mode, input-watch state (:460), hooks line |
| UI-07 | Never promises what it can't do | DONE | prompt.rs:38-50 lists what setup turned off and omits `run`/`code` lines when commands are off; mode rule :33-37 |
| UI-08 | Model and settings panel | DONE | Models tab (roles, providers, keys; app.js:359-429), Settings tab (index.html ~195-300; app.js:449-493) |
| UI-09 | Running cost on screen | DONE | index.html:35 meter, app.js:701 live, :483 detail; cost cap/warn settings |
| UI-10 | Tray icon and start with Windows | DONE | win/tray.rs:245-271 tray icon on its own thread (menu: Show, Stop the task, Start with Windows, Quit :188-214), Run-key entry `--background` (:100-118); main.rs:141-158; Settings > Start with Windows (server.rs:605) and setup step |
| UI-11 | First-run set-up | DONE | main.rs:189-195 first run opens the console; 4-step setup index.html:~330-370, app.js:608-665 (control, voice, models, shortcuts, install, start with Windows) |
| UI-12 | Type to it while it controls another app | DONE | hooks.rs:104 keys typed into Jarvis are not a takeover; runner.rs:489-497 background typing, :280-292 re-activates the target for the agent's keystrokes; steering app.rs:630 |
| UI-13 | Minimise without quitting | DONE | hide button -> main.rs:251; tray icon keeps it reachable (tray click toggles, main.rs:151); Ctrl+Shift+Space |

## TOOL: System tools (6 DONE, 1 PARTIAL)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| TOOL-01 | Run shell command, time limit | DONE | `run "…"` (dsl.rs:397, runner.rs:1287-1298 PowerShell, 60 s); gated by `allow_commands` (default off, safety.rs:242-247) and the destructive-text deny (:214-218) |
| TOOL-02 | Workspace files confined to one folder | DONE | Settings > Workspace folder (settings.rs:112, :156; server.rs:217): file writes/mkdir/copy/move/delete must be inside it (safety.rs:69-79, `inside` :122-138); reads stay possible anywhere. Off by default; `protected()` always guards Windows folders (control.rs:211) |
| TOOL-03 | Files anywhere on disk | DONE | list/read/write/append/mkdir/copy/move/delete(Recycle Bin)/find/reveal (runner.rs:1052-1071, control.rs:239-409), policy-gated (safety.rs:81-119); secret-looking files read only if setup allowed (:84-86) |
| TOOL-04 | Run code in isolated sandbox, no network | PARTIAL | `code python|powershell "…"` (dsl.rs:405-406, runner.rs:686-696, agent/tools.rs:31-66) runs as a low-integrity token in a Job Object: memory cap 512 MB, process cap, 30 s kill, no clipboard/desktop/system changes, writable only under LocalLow (win/sandbox.rs:91-132). Gap: the module states "Network is NOT blocked" (sandbox.rs:4); not Docker; policy-gated like `run` |
| TOOL-05 | Create tools at run time | DONE | `tool make NAME python|powershell "src" "what"` / `tool NAME "args"` / `tool list` (dsl.rs:407-416, runner.rs:697-716, tools.rs:79-110); listed in the prompt (runner.rs:1723) and Memory tab with delete (app.js:568-571, server.rs:542). No cap of 20 |
| TOOL-06 | System information | DONE | `sysinfo`, `processes`, `volume`, `window list` (control.rs:549, :498, :425, :45; runner.rs:1072-1076) |
| TOOL-07 | Other agents drive it via MCP | DONE | mcp.rs: tools `jarvis_do`/`status`/`stop`/`history` (:12-23, :50-108); HTTP `POST /mcp` behind the token guard (server.rs:635, :689); `Jarvis.exe --mcp` stdio bridge (mcp.rs:111-153, main.rs:62-65). Tasks run under the same setup policy and gate |

## PRIV: Privacy and data (4 DONE, 1 PARTIAL)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| PRIV-01 | No audio/video stored | DONE | WAV held in memory (server.rs:289-342), frames in memory (runner.rs:93-111). One exception: Windows recognition writes a temp WAV that is deleted when done (speech.rs:122-128, :142) |
| PRIV-02 | No telemetry | DONE | Only provider calls the owner configured; update check only on request (server.rs:615); `/api/ui-log` writes a local file (:277-285) |
| PRIV-03 | Local-only option | DONE | Settings > "Only this PC" (settings.rs:110, server.rs:211): `resolve` returns no cloud model for any role (app.rs:447-456), realtime/live session off (:434-438), STT -> Windows recogniser (:82-99), TTS -> Windows voice (server.rs:350), Ollama/LM Studio actors. Caveats: model-list calls to cloud providers with a saved key still happen at start (key only, no content); server.rs:465 `live_choice` itself ignores the flag, the UI never uses it in that state (app.js:251) |
| PRIV-04 | Secrets out of logs and errors | PARTIAL | Key-shaped strings are cut from every log line, audit line and history line (util.rs:58-64, memory.rs:33); typed/pasted/run text is logged by length only (runner.rs:2547-2565). Gap: `history.jsonl` steps and routine recipes keep typed text (steps clip 60-80 chars, runner.rs:1910; recipe the whole text, :1087-1106) and `running.json` the last steps; control names, window titles and file paths appear in the action log (runner.rs:380-387) with no secret detection beyond key shapes |
| PRIV-05 | Plain statement of what leaves the PC | DONE | Permissions > What leaves this PC names, per role, the provider and model that receive screenshots, voice, spoken text and file/clipboard text (app.js:507-518) |

## COST: Speed and cost (9 DONE)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| COST-01 | Fast cheap model acts | DONE | providers/mod.rs:413-416 default actor order starts claude-haiku-5-5, gpt-6.1-terra, gemini-3.8-flash; Fast mode (settings.rs:95) |
| COST-02 | Stable prompt prefix | DONE | prompt.rs:27-110 system text fixed per model/mode/policy, per-turn state separate; Anthropic `cache_control` chat.rs:85; WebSocket path reuses connection state (providers/ws.rs:1-10) |
| COST-03 | Small images | DONE | settings.rs:138 1280 px, JPEG q72 (runner.rs:1666), setting `image_edge` (index.html, server.rs:190); picture-free follow-ups (runner.rs:1649) |
| COST-04 | Model calls skipped | DONE | instant commands (runner.rs:1472-1502), `click "Name"` with one UIA match (:1503-1524), saved routines (:1454-1467) |
| COST-05 | Cost meter, soft warn, hard cap | DONE | app.rs:688-700 `add_usage`, runner.rs:1597-1605 warn + cap, settings.rs:87-88; models with no known price count as $0 |
| COST-06 | No billing for silence | DONE | app.js:274-295 only speech (plus pre-roll and a 900 ms tail) is sent to the live transcriber; upload path only after speech (:310-322). live_stt.rs:142-153 still bills the bytes that are sent |
| COST-07 | Warm connection | DONE | Pooled HTTP client with keep-alive (app.rs:120-125); persistent OpenAI WebSocket pool, opened ahead when the box is focused or the mic starts (`/api/warm` app.js:239-246, app.rs:176-200, providers/ws.rs:30-60, replaced after 50 min); live-session socket opened ahead (app.rs:154-174). Not warmed before the first focus/mic use |
| COST-08 | Timing at every stage | DONE | runner.rs:1701-1705 controls+picture ms and frame age, :1963-1969 first token/total/tokens, per-action ms (:380-387, :1908); UI strip/stats (app.js:698, drawFrame :165) |
| COST-09 | Repeatable speed test | DONE | bench/bench.py: 24 real tasks against the real `Jarvis.exe` and real models, each result verified (Calculator, a text box, scratch folder, Windows settings); results recorded in README. Needs a live desktop and an OpenAI key |

## SHIP: Shipping it (5 DONE, 3 PARTIAL, 1 MISSING, 1 N/A)

| # | Feature | Status | Evidence / what is absent |
|---|---|---|---|
| SHIP-01 | One installer, nothing else to install | DONE | Self-installing single exe: `--install [--no-desktop] [--quiet]` / `--uninstall [--purge]` (main.rs:62-97), setup toggle and Settings button (app.js:587-591, server.rs:577-600), install.rs:97-125 (copy, Start menu + desktop links, Settings > Apps entry, byte-for-byte SHA-256 check). Needs the WebView2 runtime, checked at start (main.rs:103-111) |
| SHIP-02 | Native host + bundled service | N/A | Superseded: one native Rust process holds window, API and agent (main.rs:1-3); there is no Python service |
| SHIP-03 | Signed | PARTIAL | scripts/release.ps1:19-26 runs signtool (SHA-256, time-stamped) and verifies when `JARVIS_SIGN_THUMBPRINT` is set. No certificate is configured: `dist\Jarvis.exe` is `NotSigned`. Needs a code-signing certificate from the owner |
| SHIP-04 | Checksums and SBOM | DONE | release.ps1:28-48 writes `dist\sbom.cdx.json` (CycloneDX 1.5 from `cargo metadata`, 419 components) and `dist\SHA256SUMS.txt`; both in `dist\` and on the v0.2.0 GitHub release alongside Jarvis.exe (gh release view) |
| SHIP-05 | Bundled runtime verified | PARTIAL | Cargo.lock pins crate versions and checksums; the SBOM lists them; the exe is hashed and the updater verifies SHA-256 (install.rs:216-222). Gaps: `release.ps1` builds with plain `cargo build --release` (not `--locked`), no signature check of dependencies, no scan for leaked build paths |
| SHIP-06 | Lean install | DONE | One 8.3 MB exe (dist\Jarvis.exe), UI and fonts compiled in, no debug files; Cargo.toml:48-53 opt-level 3, thin LTO, strip, panic=abort |
| SHIP-07 | Installer only copies files | DONE | install.rs:97-125 copies, creates two shortcuts and one Uninstall registry key, nothing is executed during install; start-with-Windows is a separate opt-in Run key. After a GUI install the app relaunches from the installed copy (server.rs:582-593) |
| SHIP-08 | Updates | DONE | install.rs:187-235 check (GitHub latest release or a JSON manifest, https only) and apply (SHA-256 must match the published one, else refused; running exe renamed aside); UI Settings > Updates (app.js:592-603, server.rs:615-633). The hash comes from the same release page as the file; the manifest itself is not signed |
| SHIP-09 | Tests without a real desktop | MISSING | No `#[test]`/`#[cfg(test)]` in desktop/ (owner forbids unit-test suites). `bench/bench.py` is a live end-to-end harness that needs a real desktop, so it does not meet this row |
| SHIP-10 | Install/uninstall checked | PARTIAL | `install::verify()` reports program, Start menu, desktop, Apps entry and startup state after every install and uninstall (install.rs:127-145, :167), logged and shown to the owner; `--quiet` returns exit codes (main.rs:70-95). Gap: no automated release step that installs, uninstalls and asserts |

---

## What remains (PARTIAL and MISSING)

PARTIAL (11):
- **SEE-10** Bind to one app: capture is a screen rectangle of the window, so an overlapping window appears in the picture (no PrintWindow). The UI picker, bound-window refusal and handle+pid+start-time check are done.
- **TALK-07** Starts before you finish speaking: starts at the first pause on partial words, not during speech.
- **LOOP-12** Sub-agents: `delegate` helpers are read-only analysers; no coding sub-agent.
- **LOOP-13** Target lookup chain: UIA name -> OCR -> screenshot; the cheap-model "choose from the list" step is absent.
- **ACT-11** Background work: UIA invoke/set/scroll and classic-edit WM_CHAR work without pointer or focus; `press`, other typing, right/double click, drag and coordinate clicks still take focus or the pointer.
- **MODEL-02** Model per role: actor, backup, checker, hear, speak exist; no coder role.
- **TOOL-04** Sandbox: low-integrity token + Job Object (no file changes, memory/time caps) but the network is not blocked and there is no Docker.
- **PRIV-04** Secrets in logs: key shapes scrubbed everywhere and typed text logged by length, but history.jsonl, routine recipes and running.json keep typed text, and control/window names are logged unredacted.
- **SHIP-03** Signed: release.ps1 signs when a certificate is configured; none is, so the shipped exe is unsigned (needs a code-signing certificate).
- **SHIP-05** Bundled runtime verified: lock file and hashes exist; no `--locked` build, no dependency-signature check, no leaked-path scan.
- **SHIP-10** Install/uninstall checked: self-verification after each install/uninstall, no automated release check.

MISSING (3):
- **MODEL-05** Provider's own computer-use tool dialects (Anthropic/OpenAI/Gemini): none; the text command language is used everywhere.
- **MODEL-11** Use an existing CLI sign-in instead of an API key: none.
- **SHIP-09** Tests that run without a real desktop: none exist (owner forbids unit-test suites).

N/A (5): LOOP-04, SAFE-11, SAFE-24, UI-05, SHIP-02 (superseded by design, see Conventions).

Smaller caveats inside DONE rows worth knowing (not counted against the score): SEE-04 has no "active display large" layout; LOOP-11's queue is in memory only; MEM-06 replay picks the first control when names repeat; SAFE-20's screenshot withholding does not recognise every password-manager process name; PRIV-03 still sends key-only model-list requests to cloud providers at start; the published v0.2.0 release asset (2026-12-18) may predate HEAD's WebSocket/live-session commits, so `dist\Jarvis.exe` (SHA-256 dcbe4e8c…f546, built 19 Dec 23:27) should be what is published.
