"""Requests that do not come through the voice model: typed in the window, sent over MCP, replayed from a routine,
or resumed after a crash. They run on the agent model (the same tools, safety gate, setup policy and checker as
the voice session), one at a time, with a queue behind the running one.

Stopping (the Stop button, Ctrl+Alt+X, the words "stop" / "never mind", MCP) cancels the running request, the
voice model's tool calls in flight, and clears the queue.
"""
from __future__ import annotations

import asyncio
import copy
import time
from collections import deque
from dataclasses import dataclass
from typing import Any, Awaitable, Callable, Protocol

from .. import logsetup
from ..agents.catalog import AgentSpec
from ..agents.runner import AgentRunner
from ..memory.store import MemoryStore, Routine
from ..policy.safety import is_stop, queued_words
from ..policy.store import SetupStore
from ..tools.windows_ui import Window
from .hub import EventHub
from .tool_executor import ToolExecutor
from .turns import Turn, TurnRecorder, current_turn

log = logsetup.get("tasks")

MAX_REQUEST = 2000
MAX_QUEUE = 20
AGENT_ROUNDS = 24
# Steps that change which window is in front or start one: give the screen a moment before the next step.
_SETTLE = {"open_app": 1.0, "focus_window": 0.5, "open_url": 1.5, "manage_window": 0.4}


@dataclass
class Toolbox:
    executor: ToolExecutor
    runner: AgentRunner
    spec: AgentSpec


class Desktop(Protocol):
    def list_windows(self) -> list[Window]: ...


class VoiceWork(Protocol):
    """What a live voice session offers the task manager."""
    async def stop_work(self, reason: str) -> bool: ...


@dataclass
class Run:
    id: str
    turn: Turn
    source: str
    task: asyncio.Task | None = None
    stop_reason: str = ""


class TaskManager:
    def __init__(self, store: SetupStore, memory: MemoryStore, hub: EventHub, recorder: TurnRecorder,
                 make_toolbox: Callable[[], Awaitable[Toolbox]], desktop: Desktop | None,
                 on_change: Callable[[], Awaitable[None]]):
        self._store, self._memory, self._hub, self._recorder = store, memory, hub, recorder
        self._make_toolbox, self._desktop, self._on_change = make_toolbox, desktop, on_change
        self.current: Run | None = None
        self.queue: deque[tuple[str, str]] = deque()      # (words, source)
        self._voice: VoiceWork | None = None
        self._voice_calls = 0
        self._waiters: dict[str, list[asyncio.Future]] = {}
        self._last_end: dict[str, dict[str, Any]] = {}
        self.recorder, self.memory = recorder, memory

    # ---- what the voice session reports ---------------------------------------------------------------
    def attach_voice(self, session: VoiceWork | None) -> None:
        self._voice = session

    def voice_call(self, delta: int) -> None:
        self._voice_calls = max(0, self._voice_calls + delta)
        if self._voice_calls == 0:
            self._pump_soon()

    @property
    def busy(self) -> bool:
        return self.current is not None or self._voice_calls > 0

    def snapshot(self) -> dict[str, Any]:
        cur = self.current
        return {"running": {"id": cur.id, "text": cur.turn.text[:200], "source": cur.source, "seconds": cur.turn.seconds,
                            "steps": len(cur.turn.steps)} if cur else None,
                "voice_busy": self._voice_calls > 0, "queue": [t for t, _ in self.queue]}

    async def changed(self) -> None:
        """Tells the windows that history, routines or notes changed (they refresh their state)."""
        await self._on_change()

    # ---- submitting ----------------------------------------------------------------------------------
    async def submit(self, text: str, source: str = "ui", queue: bool = False) -> dict[str, Any]:
        text = " ".join((text or "").split())
        if not text:
            return {"ok": False, "error": "type a request first"}
        if len(text) > MAX_REQUEST:
            return {"ok": False, "error": f"a request can be at most {MAX_REQUEST} characters"}
        if is_stop(text):
            stopped = await self.stop(f"the words '{text[:20]}'")
            return {"ok": True, "stopped": stopped}
        if not self._store.is_setup:
            return {"ok": False, "error": "Finish the one-time setup first."}
        if (rest := queued_words(text)) is not None:
            text, queue = rest, True
        if self.busy:
            if not queue:
                return {"ok": False, "busy": True,
                        "error": "Jarvis is busy. Use Queue (or start with “then …”) to run it next, or say stop."}
            if len(self.queue) >= MAX_QUEUE:
                return {"ok": False, "error": "the queue is full"}
            self.queue.append((text, source))
            log.info("queued (%d waiting)", len(self.queue))
            await self._hub.emit({"type": "queue", "queue": [t for t, _ in self.queue]})
            return {"ok": True, "queued": len(self.queue)}
        return {"ok": True, **await self._start(text, source)}

    async def _start(self, text: str, source: str, extra: str = "") -> dict[str, Any]:
        turn = Turn.new(text, source)
        run = Run(turn.id, turn, source)
        self.current = run
        self._recorder.begin(turn)
        await self._hub.emit({"type": "task_start", "run": run.id, "text": text[:200], "source": source})
        run.task = asyncio.create_task(self._execute(run, extra))
        log.info("run %s started (%s): %d chars", run.id, source, len(text))
        return {"run": run.id}

    # ---- running --------------------------------------------------------------------------------------
    async def _execute(self, run: Run, extra: str) -> None:
        turn = run.turn
        token = current_turn.set(turn)
        status, summary = "failed", ""
        try:
            status, summary = await self._work(run, extra)
        except asyncio.CancelledError:
            status, summary = "stopped", f"stopped ({run.stop_reason or 'by the owner'})"
        except Exception as e:      # a failure ends this request; the app and the queue carry on
            log.exception("run %s failed", run.id)
            status, summary = "failed", f"{type(e).__name__}: {e}"[:300]
        finally:
            current_turn.reset(token)
        entry = self._recorder.end(turn, status, summary)
        end = {"type": "task_end", "run": run.id, "status": status, "summary": summary[:600], "seconds": turn.seconds,
               "steps": len(turn.steps), "saved": entry is not None and self._store.option("keep_history")}
        self.current = None
        self._last_end[run.id] = end
        while len(self._last_end) > 50:
            self._last_end.pop(next(iter(self._last_end)))
        for fut in self._waiters.pop(run.id, []):
            if not fut.done():
                fut.set_result(end)
        await self._hub.emit(end)
        await self._on_change()
        if status != "stopped":
            self._pump_soon()

    async def _work(self, run: Run, extra: str) -> tuple[str, str]:
        turn = run.turn
        toolbox = await self._make_toolbox()

        async def observe(ev: dict[str, Any]) -> None:
            await self._hub.emit(ev)

        routine = self._memory.match_routine(turn.text) if run.source != "resume" else None
        if routine is not None:
            turn.source = "routine"
            ok, why = await self._replay(toolbox, routine, observe)
            if ok:
                self._memory.count_run(routine.name)
                return "done", f"Ran the routine “{routine.name}”: {len(routine.steps)} step(s), no model."
            log.info("routine %s failed (%s); the model takes over", routine.name, why)
            await self._hub.emit({"type": "notice", "tone": "warn",
                                  "message": f"Routine “{routine.name}” stopped ({why}). The model takes over."})
            done = "; ".join(turn.steps[-10:]) or "none"
            extra = (f"\n(A saved routine named “{routine.name}” was replayed for this request but stopped: {why}. "
                     f"Steps already done: {done}. Look at the current state, skip what is done, and finish the request: {routine.task})")
            turn.steps.append(f"routine stopped: {why}")
            task_text = routine.task or turn.text
        else:
            task_text = turn.text
        answer, finished = await toolbox.runner.run_task(
            toolbox.spec, task_text + extra, max_steps=AGENT_ROUNDS, observer=observe,
            on_round=lambda: setattr(turn, "rounds", turn.rounds + 1))
        turn.reply.append(answer)
        return ("done" if finished else "failed"), answer[:600]

    async def _replay(self, tb: Toolbox, routine: Routine, observe) -> tuple[bool, str]:
        """Runs a saved routine's tool calls in order, with no model. (False, why) at the first step that fails."""
        log.info("replaying routine %s: %d steps", routine.name, len(routine.steps))
        for i, step in enumerate(routine.steps):
            tool, args = str(step.get("tool", "")), copy.deepcopy(step.get("args") or {})
            label = f"step {i + 1} ({tool.replace('_', ' ')})"
            if "window_id" in args:
                window = await self._find_window(str(step.get("app", "")), str(step.get("title", args.get("window_title", ""))))
                if window is None:
                    return False, f"{label}: the window “{str(step.get('title') or step.get('app'))[:40]}” is not open"
                args["window_id"], args["window_title"] = window.window_id, window.title
            await observe({"type": "tool_call", "tool": tool, "args": args})
            result = await tb.executor.execute(tool, args)
            await observe({"type": "tool_result", "tool": tool, "ok": result.get("ok", False),
                           "skipped": bool(result.get("skipped") or result.get("denied")),
                           "error": str(result.get("error", ""))[:200], "summary": str(result.get("summary", ""))[:120]})
            if not result.get("ok"):
                return False, f"{label}: {str(result.get('error') or 'failed')[:100]}"
            await asyncio.sleep(_SETTLE.get(tool, 0.12))
        return True, ""

    async def _find_window(self, app: str, title: str) -> Window | None:
        """The window a recorded step meant: same program, closest title. Waits a little for one still opening."""
        if self._desktop is None:
            return None
        from ..tools.apps import score
        for attempt in range(5):
            windows = [w for w in await asyncio.to_thread(self._desktop.list_windows) if "jarvis" not in w.title.lower()]
            pool = [w for w in windows if app and w.process_name == app] or ([] if app else windows)
            if pool:
                return max(pool, key=lambda w: score(title, w.title) if title else 0.0)
            await asyncio.sleep(0.35)
        return None

    # ---- stopping, queue, resume ---------------------------------------------------------------------------
    async def stop(self, reason: str = "by the owner") -> bool:
        """Stops the running request, the voice model's work in flight, and the queue. Returns what stopped."""
        stopped = False
        cleared = len(self.queue)
        self.queue.clear()
        run = self.current
        if run and run.task and not run.task.done():
            run.stop_reason = reason
            run.task.cancel()
            stopped = True
        if self._voice is not None:
            stopped = await self._voice.stop_work(reason) or stopped
        log.info("stop requested (%s): running=%s, queue cleared=%d", reason, bool(run), cleared)
        if cleared:
            await self._hub.emit({"type": "queue", "queue": []})
        return stopped or bool(cleared)

    async def clear_queue(self) -> int:
        n = len(self.queue)
        self.queue.clear()
        await self._hub.emit({"type": "queue", "queue": []})
        return n

    def _pump_soon(self) -> None:
        if self.queue and not self.busy:
            asyncio.get_running_loop().create_task(self._pump())

    async def _pump(self) -> None:
        if self.busy or not self.queue:
            return
        text, source = self.queue.popleft()
        await self._hub.emit({"type": "queue", "queue": [t for t, _ in self.queue]})
        await self._start(text, source)

    async def resume(self) -> dict[str, Any]:
        data = self._memory.interrupted()
        if not data:
            return {"ok": False, "error": "nothing to resume"}
        if self.busy:
            return {"ok": False, "error": "Jarvis is busy"}
        self._memory.clear_interrupted()
        steps = [str(s) for s in data.get("steps") or []]
        note = (f"\n(Jarvis was interrupted part-way; steps already done: {'; '.join(steps[-15:])}. Look at the current state, "
                "skip what is done, and finish the request.)") if steps else ""
        return {"ok": True, **await self._start(str(data["text"]), "resume", extra=note)}

    async def dismiss_resume(self) -> None:
        self._memory.clear_interrupted()

    # ---- routines --------------------------------------------------------------------------------------
    def save_routine(self, entry_id: str, name: str) -> Routine:
        entry = self._memory.find(entry_id)
        if entry is None:
            raise ValueError("that history entry no longer exists")
        return self._memory.save_routine(name or str(entry.get("text", ""))[:40], str(entry.get("text", "")), list(entry.get("recipe") or []))

    # ---- waiting (MCP) ----------------------------------------------------------------------------------
    async def wait(self, run_id: str, timeout: float) -> dict[str, Any] | None:
        if run_id in self._last_end:
            return self._last_end[run_id]
        fut: asyncio.Future = asyncio.get_running_loop().create_future()
        self._waiters.setdefault(run_id, []).append(fut)
        try:
            return await asyncio.wait_for(asyncio.shield(fut), timeout)
        except asyncio.TimeoutError:
            return None
