"""A turn is one request (spoken, typed, from MCP, or a routine run) with what ran for it and how it ended.

The turn that is running travels in a ContextVar, so the tool executor can see the owner's words (for the checker),
write down each successful call (for routines and history) and update the crash checkpoint, without every tool
knowing about any of it.
"""
from __future__ import annotations

import asyncio
import contextvars
import time
import uuid
from dataclasses import dataclass, field
from typing import Any, Callable

from .. import logsetup
from ..domain.ports import Risk
from ..memory.store import Entry, MemoryStore, now_ms

log = logsetup.get("turns")

# Calls that are never part of a routine: they read, or they would repeat a side effect (a note, a tool, a delegate's
# free-form work).
_NOT_REPLAYED = {"delegate_task", "create_tool", "save_app_note", "list_windows", "find_apps"}


def replayable_call(tool: Any, name: str, args: dict[str, Any]) -> bool:
    """True if this successful call belongs in a routine: it changed something and can be repeated as is."""
    if name in _NOT_REPLAYED or getattr(tool, "risk", Risk.CHANGE) is Risk.READ:
        return False
    action = str(args.get("action", "")).lower()
    if (name == "clipboard" and action == "get") or (name == "volume" and action == "get") or (name == "file_ops" and action == "list"):
        return False
    return True


@dataclass
class Turn:
    id: str
    text: str
    source: str                                   # voice | ui | mcp | routine | resume
    started: float = field(default_factory=time.monotonic)
    ts: int = field(default_factory=now_ms)
    steps: list[str] = field(default_factory=list)
    recipe: list[dict[str, Any]] = field(default_factory=list)
    replayable: bool = True
    rounds: int = 0
    reply: list[str] = field(default_factory=list)   # what the assistant said, for the summary
    calls: int = 0
    on_change: Callable[["Turn"], None] | None = None
    _ready: asyncio.Event = field(default_factory=asyncio.Event)

    def __post_init__(self) -> None:
        if self.text:
            self._ready.set()

    @classmethod
    def new(cls, text: str, source: str) -> "Turn":
        return cls(uuid.uuid4().hex[:10], text.strip(), source)

    def set_text(self, text: str) -> None:
        self.text = text.strip()
        self._ready.set()
        self._changed()

    async def request_text(self, timeout: float = 2.5) -> str:
        """The owner's words. A spoken request's transcript can arrive a moment after the model starts to act."""
        if not self._ready.is_set():
            try:
                await asyncio.wait_for(self._ready.wait(), timeout)
            except asyncio.TimeoutError:
                pass
        return self.text

    def add_step(self, line: str, call: dict[str, Any] | None) -> None:
        self.calls += 1
        self.steps.append(line)
        if call is not None:
            self.recipe.append(call)
        self._changed()

    def _changed(self) -> None:
        if self.on_change:
            try:
                self.on_change(self)
            except Exception:      # keeping records must never break the request
                log.exception("turn change hook failed")

    @property
    def seconds(self) -> float:
        return round(time.monotonic() - self.started, 1)

    def summary(self) -> str:
        return " ".join("".join(self.reply).split())[:400]


current_turn: contextvars.ContextVar[Turn | None] = contextvars.ContextVar("jarvis_turn", default=None)


class TurnRecorder:
    """Writes the crash checkpoint while a turn runs and the history entry when it ends."""

    def __init__(self, memory: MemoryStore, keep_history: Callable[[], bool]):
        self._memory, self._keep = memory, keep_history

    def begin(self, turn: Turn) -> None:
        turn.on_change = self._checkpoint
        self._checkpoint(turn)

    def _checkpoint(self, turn: Turn) -> None:
        # A chat with no tool call is not worth resuming.
        if turn.text and (turn.calls or turn.source != "voice"):
            self._memory.checkpoint({"id": turn.id, "text": turn.text, "source": turn.source, "ts": turn.ts, "steps": turn.steps[-30:]})

    def end(self, turn: Turn, status: str, summary: str = "") -> Entry | None:
        """Finishes the turn: history entry (if kept and there is something to record) and no more checkpoint."""
        turn.on_change = None
        self._memory.clear_checkpoint()
        if not turn.text or (turn.source == "voice" and not turn.calls):
            return None
        entry = Entry(id=turn.id, ts=turn.ts, text=turn.text[:2000], status=status, summary=(summary or turn.summary())[:600],
                      source=turn.source, turns=turn.rounds, seconds=turn.seconds, steps=turn.steps[-60:],
                      recipe=turn.recipe if (turn.replayable and status == "done") else [])
        if self._keep():
            self._memory.record(entry)
            log.info("history: %s %s in %.1f s, %d step(s)", turn.id, status, turn.seconds, len(turn.steps))
        return entry
