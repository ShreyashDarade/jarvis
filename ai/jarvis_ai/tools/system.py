"""PC facts and small system controls: system info, process list, clipboard, volume. Windows only."""
import csv
import ctypes
import ctypes.wintypes as wt
import getpass
import io
import os
import platform
import shutil
import socket
import subprocess
import sys
import time
from typing import Any

from ..domain.ports import Risk


class _MemoryStatus(ctypes.Structure):
    _fields_ = [("length", ctypes.c_ulong), ("load", ctypes.c_ulong),
                ("total", ctypes.c_ulonglong), ("avail", ctypes.c_ulonglong),
                ("total_page", ctypes.c_ulonglong), ("avail_page", ctypes.c_ulonglong),
                ("total_virtual", ctypes.c_ulonglong), ("avail_virtual", ctypes.c_ulonglong),
                ("ext", ctypes.c_ulonglong)]


def _memory_gb() -> tuple[float, float] | None:
    if sys.platform != "win32":
        return None
    status = _MemoryStatus()
    status.length = ctypes.sizeof(status)
    if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
        return None
    gb = 1024 ** 3
    return round(status.total / gb, 1), round(status.avail / gb, 1)


class _PowerStatus(ctypes.Structure):
    _fields_ = [("ac", ctypes.c_ubyte), ("flag", ctypes.c_ubyte), ("percent", ctypes.c_ubyte),
                ("saver", ctypes.c_ubyte), ("life", ctypes.c_ulong), ("full", ctypes.c_ulong)]


class SystemInfo:
    name = "system_info"
    description = "Read basic facts about this PC: OS, user, host, CPU count, memory, free disk space, battery, screen size, uptime."
    parameters = {"type": "object", "properties": {}}
    risk = Risk.READ

    def run(self, args: dict[str, Any]) -> dict[str, Any]:
        info: dict[str, Any] = {"ok": True, "os": platform.platform(), "cpu_count": os.cpu_count(),
                                "host": socket.gethostname()}
        try:
            info["user"] = getpass.getuser()
        except Exception:
            pass
        if mem := _memory_gb():
            info["memory_gb_total"], info["memory_gb_free"] = mem
        disk = shutil.disk_usage(os.path.abspath(os.sep))
        info["disk_gb_free"] = round(disk.free / 1024 ** 3, 1)
        if sys.platform == "win32":
            user32, kernel32 = ctypes.windll.user32, ctypes.windll.kernel32
            info["screen"] = {"width": user32.GetSystemMetrics(0), "height": user32.GetSystemMetrics(1)}
            kernel32.GetTickCount64.restype = ctypes.c_ulonglong
            info["uptime_hours"] = round(kernel32.GetTickCount64() / 3_600_000, 1)
            power = _PowerStatus()
            if kernel32.GetSystemPowerStatus(ctypes.byref(power)) and power.flag != 128 and power.percent != 255:
                info["battery_percent"], info["on_ac_power"] = int(power.percent), bool(power.ac)
        return info


class ListProcesses:
    name = "list_processes"
    description = "List running processes (name, pid, memory in MB), largest memory first. Optional name filter."
    parameters = {"type": "object", "properties": {"filter": {"type": "string", "description": "Only names containing this text."},
                                                   "limit": {"type": "integer", "minimum": 1, "maximum": 100}},
                  "additionalProperties": False}
    risk = Risk.READ

    def run(self, args: dict[str, Any]) -> dict[str, Any]:
        needle = str(args.get("filter", "")).strip().lower()
        limit = max(1, min(int(args.get("limit") or 25), 100))
        r = subprocess.run(["tasklist", "/FO", "CSV", "/NH"], capture_output=True, text=True, timeout=20)
        if r.returncode != 0:
            return {"ok": False, "error": "tasklist failed"}
        rows = []
        for rec in csv.reader(io.StringIO(r.stdout)):
            if len(rec) < 5:
                continue
            name, pid, mem = rec[0], rec[1], rec[4]
            if needle and needle not in name.lower():
                continue
            try:
                mb = round(int("".join(ch for ch in mem if ch.isdigit()) or 0) / 1024, 1)
                rows.append({"name": name, "pid": int(pid), "memory_mb": mb})
            except ValueError:
                continue
        rows.sort(key=lambda x: -x["memory_mb"])
        return {"ok": True, "count": len(rows), "processes": rows[:limit],
                "summary": f"Listed {min(limit, len(rows))} of {len(rows)} processes"}


CF_UNICODETEXT, GMEM_MOVEABLE = 13, 0x0002
MAX_CLIPBOARD = 8000


def _clip_api():
    u, k = ctypes.windll.user32, ctypes.windll.kernel32
    u.OpenClipboard.argtypes, u.OpenClipboard.restype = [wt.HWND], wt.BOOL
    u.GetClipboardData.argtypes, u.GetClipboardData.restype = [wt.UINT], wt.HANDLE
    u.SetClipboardData.argtypes, u.SetClipboardData.restype = [wt.UINT, wt.HANDLE], wt.HANDLE
    u.EmptyClipboard.restype = wt.BOOL
    u.CloseClipboard.restype = wt.BOOL
    k.GlobalAlloc.argtypes, k.GlobalAlloc.restype = [wt.UINT, ctypes.c_size_t], wt.HGLOBAL
    k.GlobalLock.argtypes, k.GlobalLock.restype = [wt.HGLOBAL], ctypes.c_void_p
    k.GlobalUnlock.argtypes, k.GlobalUnlock.restype = [wt.HGLOBAL], wt.BOOL
    return u, k


def _open_clipboard(u) -> None:
    for _ in range(20):  # another app may hold it for a moment
        if u.OpenClipboard(None):
            return
        time.sleep(0.025)
    raise RuntimeError("the clipboard is busy")


def get_clipboard_text() -> str:
    u, k = _clip_api()
    _open_clipboard(u)
    try:
        handle = u.GetClipboardData(CF_UNICODETEXT)
        if not handle:
            return ""
        ptr = k.GlobalLock(handle)
        try:
            return ctypes.wstring_at(ptr) if ptr else ""
        finally:
            k.GlobalUnlock(handle)
    finally:
        u.CloseClipboard()


def set_clipboard_text(text: str) -> None:
    u, k = _clip_api()
    data = (text + "\0").encode("utf-16-le")
    handle = k.GlobalAlloc(GMEM_MOVEABLE, len(data))
    if not handle:
        raise RuntimeError("out of memory")
    ptr = k.GlobalLock(handle)
    ctypes.memmove(ptr, data, len(data))
    k.GlobalUnlock(handle)
    _open_clipboard(u)
    try:
        u.EmptyClipboard()
        if not u.SetClipboardData(CF_UNICODETEXT, handle):
            raise RuntimeError("could not set the clipboard")
    finally:
        u.CloseClipboard()


class Clipboard:
    name = "clipboard"
    description = "Read ('get') or replace ('set') the text on the Windows clipboard."
    parameters = {"type": "object", "properties": {"action": {"type": "string", "enum": ["get", "set"]},
                                                   "text": {"type": "string", "description": "Text to place on the clipboard (set)."}},
                  "required": ["action"], "additionalProperties": False}
    risk = Risk.CHANGE

    def audit_args(self, args: dict[str, Any]) -> dict[str, Any]:
        return {"action": args.get("action"), "text_length": len(str(args.get("text", "")))}

    def run(self, args: dict[str, Any]) -> dict[str, Any]:
        action = str(args.get("action", "")).lower()
        try:
            if action == "get":
                text = get_clipboard_text()
                return {"ok": True, "text": text[:MAX_CLIPBOARD], "length": len(text), "summary": f"Read {len(text)} characters from the clipboard"}
            if action == "set":
                text = str(args.get("text", ""))
                set_clipboard_text(text)
                return {"ok": True, "length": len(text), "summary": f"Put {len(text)} characters on the clipboard"}
        except Exception as e:
            return {"ok": False, "error": str(e)}
        return {"ok": False, "error": "action must be get or set"}


# Core Audio endpoint volume through a one-off PowerShell script (absolute level, no extra packages).
_VOLUME_PS = r"""
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
[Guid("5CDF2C82-841E-4546-9722-0CF74078229A"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioEndpointVolume { int f(); int g(); int h(); int i(); int SetMasterVolumeLevelScalar(float l, Guid c); int j();
  int GetMasterVolumeLevelScalar(out float l); int k(); int l(); int m(); int n(); int SetMute([MarshalAs(UnmanagedType.Bool)] bool m, Guid c); int GetMute(out bool m); }
[Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDevice { int Activate(ref Guid id, int ctx, IntPtr p, [MarshalAs(UnmanagedType.IUnknown)] out object o); }
[Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceEnumerator { int f(); int GetDefaultAudioEndpoint(int flow, int role, out IMMDevice d); }
[ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class MMDeviceEnumerator { }
public static class Vol {
  static IAudioEndpointVolume Ep() { var e = (IMMDeviceEnumerator)(new MMDeviceEnumerator()); IMMDevice d; e.GetDefaultAudioEndpoint(0, 1, out d);
    var g = typeof(IAudioEndpointVolume).GUID; object o; d.Activate(ref g, 23, IntPtr.Zero, out o); return (IAudioEndpointVolume)o; }
  public static float Get() { float l; Ep().GetMasterVolumeLevelScalar(out l); return l; }
  public static bool Muted() { bool m; Ep().GetMute(out m); return m; }
  public static void Set(float l) { Ep().SetMasterVolumeLevelScalar(l, Guid.Empty); }
  public static void Mute(bool m) { Ep().SetMute(m, Guid.Empty); }
}
'@
"""


class Volume:
    name = "volume"
    description = "Get or change the main speaker volume. action: get, set (level 0-100), mute, unmute."
    parameters = {"type": "object", "properties": {"action": {"type": "string", "enum": ["get", "set", "mute", "unmute"]},
                                                   "level": {"type": "integer", "minimum": 0, "maximum": 100}},
                  "required": ["action"], "additionalProperties": False}
    risk = Risk.CHANGE

    def run(self, args: dict[str, Any]) -> dict[str, Any]:
        action = str(args.get("action", "")).lower()
        step = {"get": "", "mute": "[Vol]::Mute($true);", "unmute": "[Vol]::Mute($false);"}.get(action)
        if action == "set":
            try:
                level = max(0, min(int(args["level"]), 100))
            except (KeyError, TypeError, ValueError):
                return {"ok": False, "error": "set needs a level from 0 to 100"}
            step = f"[Vol]::Set({level / 100:.2f});"
        if step is None:
            return {"ok": False, "error": "action must be get, set, mute or unmute"}
        script = _VOLUME_PS + step + "'{0} {1}' -f [int]([Vol]::Get()*100), [Vol]::Muted()"
        try:
            r = subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
                               capture_output=True, text=True, timeout=30)
        except subprocess.TimeoutExpired:
            return {"ok": False, "error": "volume control timed out"}
        out = r.stdout.strip().splitlines()[-1:] or [""]
        parts = out[0].split()
        if r.returncode != 0 or len(parts) != 2:
            return {"ok": False, "error": "no audio output device could be controlled"}
        level, muted = int(parts[0]), parts[1].lower() == "true"
        return {"ok": True, "level": level, "muted": muted,
                "summary": f"Volume is {level}%" + (" (muted)" if muted else "")}
