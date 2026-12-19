"""LiveTransport implementations for OpenAI voice models.

* OpenAILiveTransport: gpt-live-* over wss://.../v1/live/sessions (a voice model that delegates tool work to a backend model).
* OpenAIRealtimeTransport: gpt-realtime-* over wss://.../v1/realtime. The model calls the tools itself, so there is no
  delegation hop. Its events are translated into the live-session events AssistantSession already understands.
"""
import json
from dataclasses import dataclass
from typing import Any, AsyncIterator

import websockets

from .. import logsetup

log = logsetup.get("openai")

URL = "wss://api.openai.com/v1/live/sessions"
REALTIME_URL = "wss://api.openai.com/v1/realtime"
RATE = 24000


@dataclass(frozen=True)
class LiveSettings:
    api_key: str
    live_model: str              # chosen from the provider's live model list
    backend_model: str
    voice: str
    tool_schemas: list[dict[str, Any]]
    live_instructions: str
    backend_instructions: str
    transcribe_model: str = ""   # optional, from the live list
    direct_instructions: str = ""   # one prompt for models that call tools themselves


def build_session_start(s: LiveSettings) -> dict[str, Any]:
    return {
        "type": "session.start",
        "event_id": "event_start",
        "session": {
            "model": s.live_model,
            "instructions": s.live_instructions,
            "audio": {"format": {"type": "audio/pcm", "rate": RATE}, "output": {"voice": s.voice}},
            "delegation": {"type": "responses", "responses": {
                "model": s.backend_model,
                "instructions": s.backend_instructions,
                "tools": s.tool_schemas,
                "tool_choice": "auto",
                "parallel_tool_calls": False,
            }},
        },
    }


def build_realtime_update(s: LiveSettings) -> dict[str, Any]:
    audio_in: dict[str, Any] = {"format": {"type": "audio/pcm", "rate": RATE}, "turn_detection": {"type": "semantic_vad"}}
    if s.transcribe_model:
        audio_in["transcription"] = {"model": s.transcribe_model}
    return {
        "type": "session.update",
        "session": {
            "type": "realtime",
            "model": s.live_model,
            "instructions": s.direct_instructions or s.live_instructions,
            "output_modalities": ["audio"],
            "audio": {"input": audio_in,
                      "output": {"format": {"type": "audio/pcm", "rate": RATE}, "voice": s.voice}},
            "tools": s.tool_schemas,
            "tool_choice": "auto",
        },
    }


class OpenAILiveTransport:
    def __init__(self, settings: LiveSettings):
        self._settings = settings
        self._ws = None

    async def open(self) -> None:
        log.info("connecting live session model=%s", self._settings.live_model)
        self._ws = await websockets.connect(
            URL, additional_headers={"Authorization": f"Bearer {self._settings.api_key}"}
        )
        await self.send(build_session_start(self._settings))

    async def send(self, event: dict[str, Any]) -> None:
        await self._ws.send(json.dumps(event))

    async def events(self) -> AsyncIterator[dict[str, Any]]:
        async for message in self._ws:
            event = json.loads(message)
            yield event
            if event.get("type") == "session.closed":
                return

    async def close(self) -> None:
        if self._ws is None:
            return
        try:
            await self._ws.send(json.dumps({"type": "session.close"}))
        except Exception:
            pass
        await self._ws.close()


class OpenAIRealtimeTransport:
    """gpt-realtime-*: translates between the Realtime API and the live-session events used by AssistantSession."""

    supports_text_items = True     # a system message can be added to the conversation (used to announce a routine)

    def __init__(self, settings: LiveSettings):
        self._settings = settings
        self._ws = None
        self._response_active = False
        self._create_pending = False
        self._transcribed: set[str] = set()   # items whose transcript already streamed as deltas

    async def open(self) -> None:
        log.info("connecting realtime session model=%s", self._settings.live_model)
        self._ws = await websockets.connect(
            f"{REALTIME_URL}?model={self._settings.live_model}",
            additional_headers={"Authorization": f"Bearer {self._settings.api_key}"},
        )
        await self._raw(build_realtime_update(self._settings))

    async def _raw(self, event: dict[str, Any]) -> None:
        await self._ws.send(json.dumps(event))

    async def send(self, event: dict[str, Any]) -> None:
        kind = event.get("type")
        if kind == "session.input_audio.append":
            await self._raw({"type": "input_audio_buffer.append", "audio": event["audio"]})
        elif kind == "response.item.create":
            await self._raw({"type": "conversation.item.create", "item": event["item"]})
        elif kind == "response.create":
            if self._response_active:        # one response at a time: fire it when the current one finishes
                self._create_pending = True
            else:
                self._response_active = True
                await self._raw({"type": "response.create"})
        else:
            await self._raw(event)

    async def cancel_response(self) -> bool:
        """Stops the reply the model is giving (or about to give). True if there was one."""
        self._create_pending = False
        if not self._response_active:
            return False
        await self._raw({"type": "response.cancel"})
        return True

    async def update_tools(self, schemas: list[dict[str, Any]]) -> None:
        """Gives the model a changed tool list mid-session (for example a tool it just saved)."""
        await self._raw({"type": "session.update", "session": {"type": "realtime", "tools": schemas}})

    async def events(self) -> AsyncIterator[dict[str, Any]]:
        started = False
        async for message in self._ws:
            ev = json.loads(message)
            kind = ev.get("type", "")
            if kind == "session.updated" and not started:
                started = True
                yield {"type": "session.started"}
            elif kind in ("response.output_audio.delta", "response.audio.delta"):
                yield {"type": "session.output_audio.delta", "delta": ev["delta"]}
            elif kind in ("response.output_audio_transcript.delta", "response.audio_transcript.delta"):
                yield {"type": "session.output_transcript.delta", "delta": ev["delta"]}
            elif kind == "conversation.item.input_audio_transcription.delta":
                self._transcribed.add(ev.get("item_id", ""))
                yield {"type": "session.input_transcript.delta", "delta": ev.get("delta", "")}
            elif kind == "conversation.item.input_audio_transcription.completed":
                if ev.get("item_id", "") not in self._transcribed and ev.get("transcript"):
                    yield {"type": "session.input_transcript.delta", "delta": ev["transcript"]}
                self._transcribed.discard(ev.get("item_id", ""))
                yield {"type": "session.input_transcript.done", "text": ev.get("transcript", "")}
            elif kind == "input_audio_buffer.speech_started":
                yield {"type": "session.interrupted"}
            elif kind == "response.created":
                self._response_active = True
            elif kind == "response.output_item.done" and (ev.get("item") or {}).get("type") == "function_call":
                yield {"type": "response.event", "event": {"type": "response.output_item.done", "item": ev["item"]}}
            elif kind == "response.done":
                self._response_active = False
                calls = sum(1 for o in (ev.get("response") or {}).get("output", []) if o.get("type") == "function_call")
                yield {"type": "session.response_done", "calls": calls}
                if self._create_pending:
                    self._create_pending = False
                    self._response_active = True
                    await self._raw({"type": "response.create"})
            elif kind == "error":
                code = (ev.get("error") or {}).get("code", "")
                if code == "conversation_already_has_active_response":
                    self._create_pending = True      # not fatal: it will be re-sent when the active response ends
                elif code == "response_cancel_not_active":
                    self._response_active = False    # the reply had already finished: nothing to cancel
                else:
                    self._response_active = False
                    yield ev
            elif kind in ("session.closed",):
                yield ev
                return

    async def close(self) -> None:
        if self._ws is not None:
            await self._ws.close()
