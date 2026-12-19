"""One rotating log file for the AI side. Records every stage and every UI click forwarded by the gateway.

Never log secrets here: API keys are never passed to any logger (and anything shaped like one is scrubbed anyway), and the internal gateway secret travels in
a URL, so the libraries that print URLs are held at WARNING.
"""
import logging
from logging.handlers import RotatingFileHandler
from pathlib import Path

from .scrub import ScrubFormatter

NAME = "jarvis"


def setup_logging(path: Path) -> logging.Logger:
    log = logging.getLogger(NAME)
    if log.handlers:
        return log
    log.setLevel(logging.DEBUG)
    handler = RotatingFileHandler(Path(path), maxBytes=2_000_000, backupCount=3, encoding="utf-8")
    handler.setFormatter(ScrubFormatter("%(asctime)s.%(msecs)03d %(levelname)-7s %(name)s: %(message)s", "%Y-%m-%d %H:%M:%S"))
    log.addHandler(handler)
    log.propagate = False
    for noisy in ("websockets", "httpx", "httpcore", "asyncio"):
        logging.getLogger(noisy).setLevel(logging.WARNING)
    return log


def get(name: str) -> logging.Logger:
    return logging.getLogger(f"{NAME}.{name}")
