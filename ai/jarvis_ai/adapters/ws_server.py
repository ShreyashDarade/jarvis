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
from ..application.session import AssistantSession
from ..domain.ports import AuditLog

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
    def __init__(self, host: str, port: int, secret: str, controller: Controller, build: SessionBuilder, audit: AuditLog):
        if not secret:
            raise ValueError("a shared secret is required")
        self._host, self._port, self._secret = host, port, secret
        self._control, self._build, self._audit = controller, build, audit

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
            log.info("gateway disconnected (audio chunks received: %d)", audio_chunks)
            if session:
                await session.close()
            if upstream:
                upstream.cancel()
