"""Orchestrates one conversation: model events in, UI events out, tool calls in between.

It also keeps the turn log: each spoken request becomes a Turn (the words, the tool calls that ran, how it ended),
which feeds the history file, routines and the crash checkpoint. Spoken stop words ("stop", "never mind") stop the
work instead of becoming a request, and a spoken routine name replays the routine without the model.
"""
import asyncio
import json
from typing import Any, Callable

from .. import logsetup
from ..domain.ports import AuditLog, EventSink, LiveTransport
from ..policy.safety import is_stop
from .tool_executor import ToolExecutor
from .turns import Turn, current_turn

log = logsetup.get("session")


class AssistantSession:
    def __init__(self, transport: LiveTransport, executor: ToolExecutor, sink: EventSink, audit: AuditLog,
                 tasks: Any = None, tool_schemas: Callable[[], list[dict[str, Any]]] | None = None):
        self._transport, self._executor, self._sink, self._audit = transport, executor, sink, audit
        self._tasks, self._tool_schemas = tasks, tool_schemas       # TaskManager and the voice model's tool list
        self._calls: set[asyncio.Task] = set()
        self._counts: dict[str, int] = {}
        self._turn: Turn | None = None
        self._user_buf = ""

    async def run(self) -> None:
        self._audit.record("session_start")
        log.info("session starting")
        if self._tasks:
            self._tasks.attach_voice(self)
        try:
            await self._transport.open()
            log.info("upstream connected")
            async for event in self._transport.events():
                await self._handle(event)
        finally:
            for task in self._calls:
                task.cancel()
            await self._end_turn("stopped" if self._turn and self._turn.calls else "done")
            if self._tasks:
                self._tasks.attach_voice(None)
            self._audit.record("session_end")
            log.info("session ended; upstream events: %s", self._counts)

    async def send_audio(self, b64: str) -> None:
        await self._transport.send({"type": "session.input_audio.append", "audio": b64})

    async def close(self) -> None:
        await self._transport.close()

    # ---- stopping ------------------------------------------------------------------------------------
    async def stop_work(self, reason: str) -> bool:
        """Cancels the voice model's tool calls in flight and its current reply. True if anything was running."""
        had = bool(self._calls)
        pending = list(self._calls)
        for task in pending:
            task.cancel()
        if pending:
            await asyncio.gather(*pending, return_exceptions=True)
        cancel = getattr(self._transport, "cancel_response", None)
        if cancel:
            had = bool(await cancel()) or had
        await self._sink.emit({"type": "interrupt"})
        await self._end_turn("stopped" if self._turn and self._turn.calls else "done")
        self._audit.record("stop_work", reason=reason[:80], had_work=had)
        log.info("voice work stopped (%s): in flight=%s", reason, had)
        return had

    # ---- events from the model -----------------------------------------------------------------------
    async def _handle(self, ev: dict[str, Any]) -> None:
        kind = ev.get("type")
        self._counts[kind] = self._counts.get(kind, 0) + 1
        if self._counts[kind] == 1 or kind in ("session.started", "error"):
            log.debug("upstream event: %s", kind)
        if kind == "session.started":
            log.info("upstream ready (session.started)")
            await self._sink.emit({"type": "status", "state": "ready"})
        elif kind == "session.interrupted":
            await self._sink.emit({"type": "interrupt"})
        elif kind == "session.output_audio.delta":
            await self._flush_user()
            await self._sink.emit({"type": "audio", "data": ev["delta"]})
        elif kind == "session.input_transcript.delta":
            self._user_buf += ev["delta"]
            await self._sink.emit({"type": "transcript", "role": "user", "delta": ev["delta"]})
        elif kind == "session.input_transcript.done":
            await self._user_done(str(ev.get("text") or ""))
        elif kind == "session.output_transcript.delta":
            await self._flush_user()
            if self._turn is not None:
                self._turn.reply.append(ev["delta"])
            await self._sink.emit({"type": "transcript", "role": "assistant", "delta": ev["delta"]})
        elif kind == "session.response_done":
            await self._flush_user()
            if not ev.get("calls") and not self._calls:
                await self._end_turn("done")
        elif kind == "response.event":
            await self._flush_user()
            await self._on_backend_event(ev["event"])
        elif kind == "error":
            self._audit.record("upstream_error", error=ev)
            log.error("upstream error: %s", json.dumps(ev.get("error", ev))[:300])
            await self._sink.emit({"type": "error", "message": json.dumps(ev.get("error", ev))[:300]})

    # ---- turns ---------------------------------------------------------------------------------------
    async def _flush_user(self) -> None:
        """The model started to answer, so what was heard is complete (some transports send no 'done' event)."""
        if self._user_buf.strip():
            await self._user_done(self._user_buf)

    async def _user_done(self, text: str) -> None:
        text = (text or self._user_buf).strip()
        self._user_buf = ""
        if not text or self._tasks is None:
            return
        if is_stop(text):
            log.info("spoken stop word")
            await self._tasks.stop("the spoken words 'stop'")
            await self._sink.emit({"type": "notice", "tone": "done", "message": "Stopped."})
            return
        if self._turn is not None and not self._turn.text:
            self._turn.set_text(text)        # work began before the transcript arrived
            self._tasks.recorder.begin(self._turn)
        else:
            await self._end_turn("done")
            self._turn = Turn.new(text, "voice")
            self._tasks.recorder.begin(self._turn)
        routine = self._tasks.memory.match_routine(text)
        if routine is not None:
            await self._voice_routine(text)

    async def _end_turn(self, status: str) -> None:
        turn, self._turn = self._turn, None
        if turn is None or self._tasks is None:
            return
        if self._tasks.recorder.end(turn, status) is not None:
            await self._tasks.changed()

    async def _voice_routine(self, text: str) -> None:
        """A spoken routine name: the model already heard it, so stop what it is doing and replay without it."""
        pending = list(self._calls)
        for task in pending:
            task.cancel()
        if pending:
            await asyncio.gather(*pending, return_exceptions=True)
        cancel = getattr(self._transport, "cancel_response", None)
        if cancel:
            await cancel()
        await self._sink.emit({"type": "interrupt"})
        await self._end_turn("done")       # the routine run writes its own history entry
        result = await self._tasks.submit(text, source="voice")
        if not result.get("run"):
            await self._sink.emit({"type": "error", "message": result.get("error", "could not run the routine")})
            return
        asyncio.create_task(self._announce(result["run"]))

    async def _announce(self, run_id: str) -> None:
        end = await self._tasks.wait(run_id, 600)
        if not end or not getattr(self._transport, "supports_text_items", False):
            return
        note = (f"The user asked for a saved routine by name and it just finished: {end['status']}. {end['summary']} "
                "Tell the user the outcome in one short sentence.")
        try:
            await self._transport.send({"type": "response.item.create", "item": {
                "type": "message", "role": "system", "content": [{"type": "input_text", "text": note}]}})
            await self._transport.send({"type": "response.create"})
        except Exception:
            log.warning("could not tell the model that the routine finished")

    # ---- tool calls ----------------------------------------------------------------------------------
    async def _on_backend_event(self, inner: dict[str, Any]) -> None:
        item = inner.get("item") or {}
        if inner.get("type") == "response.output_item.done" and item.get("type") == "function_call":
            if self._tasks is not None and self._turn is None:
                self._turn = Turn.new("", "voice")      # the transcript may still be on its way
            token = current_turn.set(self._turn)         # the call's task inherits the turn
            try:
                task = asyncio.create_task(self._run_call(item))
            finally:
                current_turn.reset(token)
            self._calls.add(task)
            task.add_done_callback(self._calls.discard)

    async def _run_call(self, call: dict[str, Any]) -> None:
        try:
            args = json.loads(call.get("arguments") or "{}")
        except json.JSONDecodeError:
            args = {}
        log.info("model called %s", call["name"])
        if self._tasks:
            self._tasks.voice_call(+1)
        try:
            await self._sink.emit({"type": "tool_call", "tool": call["name"], "args": args})
            try:
                result = await self._executor.execute(call["name"], args)
            except asyncio.CancelledError:
                await self._answer(call, {"ok": False, "stopped": True, "error": "stopped by the owner"}, respond=False)
                raise
            except Exception as e:
                result = {"ok": False, "error": str(e)}
            await self._sink.emit({"type": "tool_result", "tool": call["name"], "ok": result.get("ok", False),
                                   "skipped": bool(result.get("skipped") or result.get("denied")),
                                   "error": str(result.get("error", ""))[:200],
                                   "summary": str(result.get("summary", ""))[:120]})
            if call["name"] == "create_tool" and result.get("ok") and self._tool_schemas:
                update = getattr(self._transport, "update_tools", None)
                if update:
                    await update(self._tool_schemas())     # the new tool is callable right away
            await self._answer(call, result, respond=True)
        finally:
            if self._tasks:
                self._tasks.voice_call(-1)

    async def _answer(self, call: dict[str, Any], result: dict[str, Any], respond: bool) -> None:
        try:
            await self._transport.send({
                "type": "response.item.create",
                "item": {"type": "function_call_output", "call_id": call["call_id"], "output": json.dumps(result)},
            })
            if respond:
                await self._transport.send({"type": "response.create"})
        except Exception:
            log.debug("could not send the result of %s (the connection is closing)", call.get("name"))
