"""Fans events out to every connection that is listening (the browser; MCP clients wait on their own run)."""
from __future__ import annotations

from typing import Any

from ..domain.ports import EventSink


class EventHub:
    def __init__(self) -> None:
        self._sinks: list[EventSink] = []

    def add(self, sink: EventSink) -> None:
        self._sinks.append(sink)

    def remove(self, sink: EventSink) -> None:
        if sink in self._sinks:
            self._sinks.remove(sink)

    @property
    def listening(self) -> bool:
        return bool(self._sinks)

    async def emit(self, event: dict[str, Any]) -> None:
        for sink in list(self._sinks):
            await sink.emit(event)
