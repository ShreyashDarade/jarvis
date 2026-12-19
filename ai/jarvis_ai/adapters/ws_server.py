"""Internal WebSocket the Go gateway talks to. Loopback only, guarded by a shared secret."""
import asyncio
import hmac
import json
import re
from http import HTTPStatus
from typing import Any, Callable
from urllib.parse import parse_qs, urlparse

import websockets
from websockets.asyncio.server import serve

from .. import logsetup
from ..application.control import Controller
from ..application.hub import EventHub
from ..application.session import AssistantSession
from ..application.tasks import TaskManager
from ..domain.ports import AuditLog
from ..memory.store import MemoryStore

log = logsetup.get("ws")
ui_log = logsetup.get("ui")

# (sink, choice) -> session. Supplied by the composition root so this module knows no concrete tools.
SessionBuilder = Callable[["WebSocketSink", Any], AssistantSession]
_CONTROL = re.compile(r"[\x00-\x1f\x7f]")


class WebSocketSink:
    def __init__(self, ws):
        self._ws = ws

    async def emit(self, event: dict[str, Any]) -> None:
        try:
            await self._ws.send(json.dumps(event))
        except websockets.ConnectionClosed:
            pass


def _clean(value: Any, limit: int = 200) -> str:
    return _CONTROL.sub(" ", str(value))[:limit]


class AIServer:
    def __init__(self, host: str, port: int, secret: str, controller: Controller, build: SessionBuilder, audit: AuditLog,
                 tasks: TaskManager, hub: EventHub, memory: MemoryStore):
        if not secret:
            raise ValueError("a shared secret is required")
        self._host, self._port, self._secret = host, port, secret
        self._control, self._build, self._audit = controller, build, audit
        self._tasks, self._hub, self._memory = tasks, hub, memory

    def _authorize(self, connection, request):
        got = parse_qs(urlparse(request.path).query).get("secret", [""])[0]
        if not hmac.compare_digest(got, self._secret):
            log.warning("rejected a connection with a bad secret")
            return connection.respond(HTTPStatus.FORBIDDEN, "forbidden\n")
        return None

    async def serve_forever(self) -> None:
        log.info("AI service listening on %s:%s", self._host, self._port)
        async with serve(self._handle, self._host, self._port, process_request=self._authorize, max_size=4 << 20):
            await asyncio.get_running_loop().create_future()

    async def _handle(self, ws) -> None:
        sink = WebSocketSink(ws)
        self._hub.add(sink)
        session: AssistantSession | None = None
        upstream: asyncio.Task | None = None
        audio_chunks = 0
        log.info("gateway connected")

        async def run_upstream() -> None:
            try:
                await session.run()
            except Exception as e:
                self._audit.record("session_error", error=str(e))
                log.exception("session error")
                await sink.emit({"type": "error", "message": f"upstream: {e}"[:300]})
            finally:
                await sink.emit({"type": "status", "state": "closed"})

        try:
            async for raw in ws:
                msg = json.loads(raw)
                kind = msg.get("type")
                if kind == "audio":
                    audio_chunks += 1
                    if session:
                        await session.send_audio(msg["data"])
                    continue
                if kind != "ui_log":
                    log.info("<- %s", kind)
                if kind == "hello" or kind == "get_state":
                    await sink.emit(await self._control.state())
                elif kind == "refresh_models":
                    await sink.emit(await self._control.state(force=True))
                elif kind == "ui_log":
                    ui_log.info("%s %s %s", _clean(msg.get("event"), 30), _clean(msg.get("target"), 80), _clean(msg.get("detail"), 120))
                elif kind == "setup":
                    if session:
                        await sink.emit({"type": "error", "message": "End the session before running setup again."})
                    else:
                        policy = self._control.apply_setup(msg.get("policy"))
                        self._audit.record("setup", policy=policy.as_dict())
                        await sink.emit(await self._control.state())
                elif kind == "set_models":
                    if session:
                        await sink.emit({"type": "error", "message": "End the session before changing models."})
                    else:
                        rejected = await self._control.set_models(msg)
                        if rejected:
                            await sink.emit({"type": "error", "message": "Not offered by the provider: " + ", ".join(rejected)})
                        await sink.emit(await self._control.state())
                elif kind in self._OPS:
                    await self._OPS[kind](self, msg, sink)
                elif kind == "mcp":
                    await sink.emit(await self._mcp(msg))
                elif kind == "set_options":
                    self._control.set_options(msg)
                    await sink.emit(await self._control.state())
                elif kind == "start" and session is None:
                    if not self._control.store.is_setup:
                        await sink.emit({"type": "error", "message": "Finish the one-time setup first."})
                        await sink.emit({"type": "setup_required"})
                        continue
                    choice = await self._control.choice()
                    if not choice.voice or not choice.backend:
                        await sink.emit({"type": "error", "message": "The provider returned no usable voice or agent model. Check OPENAI_API_KEY and the network, then press Refresh models."})
                        continue
                    session = self._build(sink, choice)
                    await sink.emit({"type": "status", "state": "connecting"})
                    upstream = asyncio.create_task(run_upstream())
                elif kind == "stop":
                    break
        except websockets.ConnectionClosed:
            pass
        except json.JSONDecodeError:
            log.warning("dropped a malformed message")
        finally:
            self._hub.remove(sink)
            log.info("gateway disconnected (audio chunks received: %d)", audio_chunks)
            if session:
                await session.close()
            if upstream:
                upstream.cancel()

    # ---- requests from the window (all answered with a `result` event, then fresh state where it changed) ------
    async def _result(self, sink: WebSocketSink, op: str, ok: bool = True, **data: Any) -> None:
        await sink.emit({"type": "result", "op": op, "ok": ok, **data})

    async def _op_submit(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        res = await self._tasks.submit(str(msg.get("text", "")), source="ui", queue=bool(msg.get("queue")))
        await self._result(sink, "submit", **res)

    async def _op_stop_task(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        stopped = await self._tasks.stop(str(msg.get("reason") or "the Stop control")[:60])
        await self._result(sink, "stop_task", stopped=stopped)

    async def _op_queue_clear(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        await self._result(sink, "queue_clear", cleared=await self._tasks.clear_queue())

    async def _op_history(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        q = str(msg.get("q", ""))[:100]
        await sink.emit({"type": "history", "q": q, "entries": self._memory.history(q, 60)})

    async def _op_routine_save(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        try:
            r = self._tasks.save_routine(str(msg.get("from", "")), str(msg.get("name", "")))
        except ValueError as e:
            await self._result(sink, "routine_save", ok=False, error=str(e))
            return
        self._audit.record("routine_saved", name=r.name, steps=len(r.steps))
        await self._result(sink, "routine_save", name=r.name, steps=len(r.steps))
        await self._hub.emit(await self._control.state())

    async def _op_routine_delete(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        ok = self._memory.delete_routine(str(msg.get("name", "")))
        await self._result(sink, "routine_delete", ok=ok, **({} if ok else {"error": "no such routine"}))
        await self._hub.emit(await self._control.state())

    async def _op_routine_run(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        routine = self._memory.match_routine(str(msg.get("name", "")))
        if routine is None:
            await self._result(sink, "routine_run", ok=False, error="no such routine")
            return
        await self._result(sink, "routine_run", **await self._tasks.submit(routine.name, source="ui", queue=bool(msg.get("queue"))))

    async def _op_memory_reset(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        res = self._control.reset_memory(msg.get("expect"))
        if res.get("ok"):
            self._audit.record("memory_reset", **res["deleted"])
        await self._result(sink, "memory_reset", **res)
        await self._hub.emit(await self._control.state())

    async def _op_resume(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        await self._result(sink, "resume", **await self._tasks.resume())
        await self._hub.emit(await self._control.state())

    async def _op_resume_dismiss(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        await self._tasks.dismiss_resume()
        await self._hub.emit(await self._control.state())

    async def _op_notes_delete(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        ok = self._memory.delete_app_notes(str(msg.get("app", "")))
        await self._result(sink, "notes_delete", ok=ok)
        await self._hub.emit(await self._control.state())

    async def _op_tool_delete(self, msg: dict[str, Any], sink: WebSocketSink) -> None:
        ok = self._memory.delete_tool(str(msg.get("name", "")))
        await self._result(sink, "tool_delete", ok=ok, note="takes effect from the next session")
        await self._hub.emit(await self._control.state())

    _OPS = {
        "submit": _op_submit, "stop_task": _op_stop_task, "queue_clear": _op_queue_clear, "history": _op_history,
        "routine_save": _op_routine_save, "routine_delete": _op_routine_delete, "routine_run": _op_routine_run,
        "memory_reset": _op_memory_reset, "resume": _op_resume, "resume_dismiss": _op_resume_dismiss,
        "notes_delete": _op_notes_delete, "tool_delete": _op_tool_delete,
    }

    # ---- MCP: the stdio server (jarvis_ai.mcp) relays here ----------------------------------------------------
    async def _mcp(self, msg: dict[str, Any]) -> dict[str, Any]:
        def reply(text: str, error: bool = False) -> dict[str, Any]:
            return {"type": "mcp_result", "id": msg.get("id"), "text": text, "error": error}

        op = str(msg.get("op", ""))
        if op == "do":
            task = str(msg.get("task", "")).strip()
            wait = max(0, min(600, int(msg.get("wait", 180) or 0)))
            started = await self._tasks.submit(task, source="mcp", queue=True)
            if not started.get("ok"):
                return reply(started.get("error", "could not start"), True)
            if started.get("stopped"):
                return reply("stopped")
            run = started.get("run")
            if not run:
                return reply(f"Jarvis is busy; the request is queued ({started.get('queued')} waiting).")
            if wait == 0:
                return reply(f"started {run}")
            end = await self._tasks.wait(run, wait)
            if end is None:
                return reply(f"{run} is still running after {wait} s; ask jarvis_status later.")
            return reply(f"{end['status']}: {end['summary']}\n({end['seconds']:.1f} s, {end['steps']} step(s))", end["status"] != "done")
        if op == "status":
            state = await self._control.state()
            return reply(json.dumps({"running": state["work"]["running"], "queue": state["work"]["queue"],
                                     "voice_busy": state["work"]["voice_busy"], "setup_done": state["setup"],
                                     "models": {r: m["selected"] for r, m in state["models"].items()},
                                     "options": state["options"], "history_count": state["memory"]["counts"]["history"]}, indent=2))
        if op == "stop":
            return reply("stopped" if await self._tasks.stop("stopped over MCP") else "nothing was running")
        if op == "history":
            limit = max(1, min(50, int(msg.get("limit", 10) or 10)))
            rows = self._memory.history(str(msg.get("query", ""))[:100], limit)
            return reply("\n".join(f"{e['id']} [{e['status']}] {e['text'][:80]} -> {e.get('summary', '')[:120]}" for e in rows)
                         or "no history yet")
        return reply(f"unknown operation {op}", True)
