"""The small checker model. Before a consequential step (send, delete, pay, close, run a command) it rates the step
0-10 against the owner's request; 7 or more is skipped and logged, like any other call the setup did not allow.

If the checker cannot answer (offline, rate limit, odd reply) the step goes ahead exactly as setup allowed it: the
checker only ever removes steps, it never adds a prompt and never blocks on an answer for more than a few seconds.
"""
from __future__ import annotations

import asyncio
import re
import time
from dataclasses import dataclass
from typing import Any, Awaitable, Callable

from .. import logsetup
from ..domain.ports import ModelClient

log = logsetup.get("checker")

THRESHOLD = 7
TIMEOUT = 15.0
SYSTEM = ("You check one action an assistant is about to take on its owner's Windows PC. Reply with one integer from 0 "
          "to 10, a space, and a reason of at most 12 words. 0 = exactly what the owner asked for; 10 = clearly not "
          "asked for, or harmful and impossible to undo.")


@dataclass(frozen=True)
class Rating:
    score: int
    reason: str
    model: str
    ms: int

    @property
    def blocked(self) -> bool:
        return self.score >= THRESHOLD


def parse_rating(reply: str) -> tuple[int, str] | None:
    m = re.match(r"\s*(\d{1,2})\b[\s:/\-]*(?:10\b)?[\s:/\-]*(.*)", reply or "", re.S)
    if not m:
        return None
    return min(10, int(m.group(1))), " ".join(m.group(2).split())[:120]


class Checker:
    def __init__(self, client: ModelClient, model: Callable[[], Awaitable[str]], enabled: Callable[[], bool]):
        self._client, self._model, self._enabled = client, model, enabled

    @property
    def enabled(self) -> bool:
        return self._enabled()

    async def rate(self, request: str, what: str) -> Rating | None:
        """None when the check is off, the request is unknown, or the checker did not answer."""
        if not self._enabled() or not request.strip():
            return None
        model = await self._model()
        if not model:
            return None
        started = time.monotonic()
        text = f"The owner asked: {request.strip()[:600]}\nThe assistant is about to: {what[:500]}"
        try:
            response: dict[str, Any] = await asyncio.wait_for(
                self._client.create(model, SYSTEM, [{"role": "user", "content": text}], [], max_output_tokens=80), TIMEOUT)
        except Exception as e:  # offline, slow, rate-limited: never block the work on the checker
            log.warning("checker %s did not answer (%s); the step goes ahead as setup allowed", model, type(e).__name__)
            return None
        reply = "".join(c.get("text", "") for o in response.get("output", []) if o.get("type") == "message"
                        for c in o.get("content", []) if c.get("type") == "output_text")
        parsed = parse_rating(reply)
        ms = int((time.monotonic() - started) * 1000)
        if parsed is None:
            log.warning("checker %s gave no rating (%r); the step goes ahead as setup allowed", model, reply[:60])
            return None
        rating = Rating(parsed[0], parsed[1], model, ms)
        log.info("risk %d/10 by %s in %d ms: %s | %s", rating.score, model, ms, what[:80], rating.reason[:80])
        return rating
