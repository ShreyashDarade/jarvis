"""Anything shaped like an API key or a bearer token is cut out of every log line, the audit log, the
history file and the checkpoint, whatever wrote it (provider error bodies, command text, file names)."""
from __future__ import annotations

import logging
import re
from typing import Any

# Same shapes as the desktop app: sk-..., AIza..., gsk_..., xai-..., "Bearer ...", gh?_...
_KEY = re.compile(
    r"(sk-(ant-|or-|proj-)?[A-Za-z0-9_\-]{16,}"
    r"|AIza[0-9A-Za-z_\-]{30,}"
    r"|gsk_[A-Za-z0-9]{20,}"
    r"|xai-[A-Za-z0-9]{20,}"
    r"|(?i:bearer)\s+[A-Za-z0-9._\-]{20,}"
    r"|gh[pousr]_[A-Za-z0-9]{30,})"
)
REDACTED = "[key removed]"


def scrub(text: str) -> str:
    return _KEY.sub(REDACTED, text) if text else text


def scrub_obj(value: Any) -> Any:
    """The same, applied to every string inside nested dicts, lists and tuples."""
    if isinstance(value, str):
        return scrub(value)
    if isinstance(value, dict):
        return {k: scrub_obj(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [scrub_obj(v) for v in value]
    return value


class ScrubFormatter(logging.Formatter):
    """Scrubs the finished line (message, arguments and traceback) before it is written."""

    def format(self, record: logging.LogRecord) -> str:
        return scrub(super().format(record))
