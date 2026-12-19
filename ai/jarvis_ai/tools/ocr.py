"""Screen text recognition with the Windows 10/11 built-in OCR (Windows.Media.Ocr), no extra packages.

`ocr_screen` captures the foreground window the model just inspected (GDI, no Pillow or Tesseract needed), hands
the picture to a small PowerShell script that calls the WinRT recognizer, and returns the text lines with
their positions in the window's own coordinates, ready for click_in_window. Everything runs on this PC: the
picture is a temp file that is deleted as soon as it has been read.
"""
from __future__ import annotations

import json
import os
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any, Callable

from ..domain.ports import Risk
from .windows_ui import _WindowTool

SCRIPT = Path(__file__).with_name("ocr.ps1")
MAX_DIMENSION = 2600          # Windows.Media.Ocr.OcrEngine.MaxImageDimension
MAX_LINES = 80
TIMEOUT = 25


def recognize_image(path: str | os.PathLike, timeout: float = TIMEOUT) -> dict[str, Any]:
    """Runs the Windows recognizer on one image file. Returns {ok, lang, lines:[{text,x,y,w,h}]} in image
    pixels, or {ok: False, error}."""
    if os.name != "nt":
        return {"ok": False, "error": "Windows text recognition is available only on Windows"}
    try:
        res = subprocess.run(
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", str(SCRIPT),
             "-Path", str(path)],
            capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=timeout)
    except subprocess.TimeoutExpired:
        return {"ok": False, "error": f"text recognition timed out after {timeout:.0f} s"}
    except OSError as e:
        return {"ok": False, "error": f"could not start PowerShell: {e}"}
    out = (res.stdout or "").strip().splitlines()
    try:
        data = json.loads(out[-1]) if out else {}
    except ValueError:
        data = {}
    if not data.get("ok"):
        return {"ok": False, "error": data.get("error") or (res.stderr or "text recognition failed").strip()[:300]}
    return {"ok": True, "lang": data.get("lang", ""), "lines": data.get("lines") or []}


def to_window_lines(lines: list[dict[str, Any]], scale: float, origin: tuple[int, int],
                    client: tuple[int, int] | None = None) -> list[dict[str, Any]]:
    """Image pixels -> the window's client coordinates (undo the capture scale, subtract the client origin).
    With `client` (width, height), lines outside the client area (the title bar, window borders) are dropped:
    click_in_window cannot reach them."""
    ox, oy = origin
    out = []
    for ln in lines:
        x, y = round(ln["x"] / scale) - ox, round(ln["y"] / scale) - oy
        w, h = max(1, round(ln["w"] / scale)), max(1, round(ln["h"] / scale))
        cx, cy = x + w // 2, y + h // 2
        if client is not None and not (0 <= cx < client[0] and 0 <= cy < client[1]):
            continue
        out.append({"text": str(ln["text"]), "x": x, "y": y, "width": w, "height": h, "click_x": cx, "click_y": cy})
    return out


class OcrScreen(_WindowTool):
    name = "ocr_screen"
    description = (
        "Read all the text visible in a previously inspected Windows app using Windows' built-in text recognition. "
        "Returns the text lines with their positions (x, y, width, height and click_x, click_y in the window's "
        "own coordinates). Use it when read_screen finds nothing, or to read a document, chart label or image text. "
        "Optionally pass find_text to get just the lines that contain it.")
    parameters = {"type": "object", "properties": {
        "window_id": {"type": "string"}, "window_title": {"type": "string"},
        "find_text": {"type": "string", "description": "Only return lines containing this text"}},
        "required": ["window_id", "window_title"], "additionalProperties": False}
    risk = Risk.READ

    def __init__(self, desktop, recognizer: Callable[..., dict[str, Any]] = recognize_image):
        super().__init__(desktop)
        self._recognize = recognizer

    def run(self, args: dict[str, Any]) -> dict[str, Any]:
        window, failure = self._target(self._desktop, args.get("window_id"), args.get("window_title"))
        if failure:
            return failure
        capture = getattr(self._desktop, "capture", None)
        if not capture:
            return {"ok": False, "error": "screen capture is unavailable on this desktop"}
        started = time.monotonic()
        with tempfile.TemporaryDirectory(prefix="jarvis-ocr-") as tmp:
            path = os.path.join(tmp, "window.bmp")
            try:
                shot = capture(window, path, MAX_DIMENSION)
            except Exception as e:
                return {"ok": False, "error": f"could not capture the window: {e}"}
            result = self._recognize(path)
        if not result.get("ok"):
            return {"ok": False, "error": result.get("error", "text recognition failed")}
        lines = to_window_lines(result["lines"], shot["scale"], shot["origin"], (window.client_width, window.client_height))
        needle = str(args.get("find_text", "")).strip().lower()
        found = [ln for ln in lines if needle and needle in ln["text"].lower()]
        took = int((time.monotonic() - started) * 1000)
        shown = found if needle else lines
        return {"ok": True, "window_id": window.window_id, "language": result.get("lang", ""),
                "line_count": len(lines), "lines": shown[:MAX_LINES], "found": found[:10] if needle else [],
                "text": "\n".join(ln["text"] for ln in lines)[:4000], "ms": took,
                "summary": f"Read {len(lines)} line(s) of text in “{window.title}” with Windows OCR"
                           + (f" ({len(found)} match(es) for '{needle}')" if needle else "")}
