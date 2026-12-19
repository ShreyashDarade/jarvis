"""Window management for any open window: list, minimize, maximize, restore, close, move, resize."""
from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
from typing import Any

from ..domain.ports import Risk
from .windows_ui import BLOCKED_PROCESSES

SW_MINIMIZE, SW_MAXIMIZE, SW_RESTORE = 6, 3, 9
WM_CLOSE = 0x0010
SWP_NOZORDER, SWP_NOACTIVATE = 0x0004, 0x0010


def _api():
    u = ctypes.windll.user32
    u.GetWindowRect.argtypes, u.GetWindowRect.restype = [wt.HWND, ctypes.POINTER(wt.RECT)], wt.BOOL
    u.SetWindowPos.argtypes = [wt.HWND, wt.HWND, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wt.UINT]
    u.SetWindowPos.restype = wt.BOOL
    u.PostMessageW.argtypes, u.PostMessageW.restype = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM], wt.BOOL
    u.ShowWindow.argtypes, u.ShowWindow.restype = [wt.HWND, ctypes.c_int], wt.BOOL
    return u


def _is_jarvis(window) -> bool:
    return "jarvis" in window.title.lower()


class ListWindows:
    name = "list_windows"
    description = "List the open top-level windows (title, process, id)."
    parameters = {"type": "object", "properties": {}, "additionalProperties": False}
    risk = Risk.READ

    def __init__(self, desktop: Any):
        self._desktop = desktop

    def run(self, args: dict[str, Any]) -> dict[str, Any]:
        wins = [w for w in self._desktop.list_windows() if w.process_name not in BLOCKED_PROCESSES]
        rows = [{"id": w.window_id, "title": w.title[:100], "process": w.process_name} for w in wins[:40]]
        return {"ok": True, "windows": rows, "summary": f"Found {len(rows)} windows"}


class ManageWindow:
    name = "manage_window"
    description = ("Control an open window by app or title name. action: minimize, maximize, restore, close, move (x,y), "
                   "resize (width,height), or move_resize. Coordinates are screen pixels. "
                   "Use focus_window to bring a window to the front.")
    parameters = {
        "type": "object",
        "properties": {
            "action": {"type": "string", "enum": ["minimize", "maximize", "restore", "close", "move", "resize", "move_resize"]},
            "app_name": {"type": "string", "description": "App or window title, as the user says it."},
            "x": {"type": "integer"}, "y": {"type": "integer"},
            "width": {"type": "integer", "minimum": 100}, "height": {"type": "integer", "minimum": 100},
        },
        "required": ["action", "app_name"],
        "additionalProperties": False,
    }
    risk = Risk.CHANGE

    def __init__(self, desktop: Any):
        self._desktop = desktop

    def run(self, args: dict[str, Any]) -> dict[str, Any]:
        action, name = str(args.get("action", "")).lower(), str(args.get("app_name", "")).strip()
        win = self._desktop.find_by_title_or_process(name)
        if not win:
            return {"ok": False, "error": f"no open window found matching '{name}'"}
        if win.process_name in BLOCKED_PROCESSES:
            return {"ok": False, "error": f"{win.process_name} is a shell or system window and is off limits"}
        if action == "close" and _is_jarvis(win):
            return {"ok": False, "error": "refused: that is the Jarvis window; use the End session button"}
        u, hwnd = _api(), win.handle
        if action in ("minimize", "maximize", "restore"):
            u.ShowWindow(hwnd, {"minimize": SW_MINIMIZE, "maximize": SW_MAXIMIZE, "restore": SW_RESTORE}[action])
        elif action == "close":
            u.PostMessageW(hwnd, WM_CLOSE, 0, 0)  # a polite close: the app may still ask to save
        elif action in ("move", "resize", "move_resize"):
            rect = wt.RECT()
            u.GetWindowRect(hwnd, ctypes.byref(rect))
            x, y, w, h = rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top
            try:
                if action in ("move", "move_resize"):
                    x, y = int(args["x"]), int(args["y"])
                if action in ("resize", "move_resize"):
                    w, h = int(args["width"]), int(args["height"])
            except (KeyError, TypeError, ValueError):
                return {"ok": False, "error": f"{action} needs " + ("x and y" if action == "move" else "width and height" if action == "resize" else "x, y, width and height")}
            u.ShowWindow(hwnd, SW_RESTORE)
            if not u.SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE):
                return {"ok": False, "error": "Windows refused to move or resize that window"}
        else:
            return {"ok": False, "error": "unknown action"}
        done = {"minimize": "Minimized", "maximize": "Maximized", "restore": "Restored", "close": "Asked to close",
                "move": "Moved", "resize": "Resized", "move_resize": "Moved and resized"}[action]
        return {"ok": True, "window": {"id": win.window_id, "title": win.title}, "summary": f"{done} “{win.title}”"}
