"""File management anywhere on the PC: list, copy, move, recycle. Protected system paths are refused."""
from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import os
import shutil
from pathlib import Path
from typing import Any

from ..domain.ports import Risk
from . import paths

MAX_ENTRIES = 200

FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT = 0x3, 0x40, 0x10, 0x400, 0x4


class _ShFileOp(ctypes.Structure):
    _fields_ = [("hwnd", wt.HWND), ("wFunc", wt.UINT), ("pFrom", wt.LPCWSTR), ("pTo", wt.LPCWSTR),
                ("fFlags", ctypes.c_ushort), ("fAnyOperationsAborted", wt.BOOL),
                ("hNameMappings", ctypes.c_void_p), ("lpszProgressTitle", wt.LPCWSTR)]


def send_to_recycle_bin(path: Path) -> None:
    """Moves a file or folder to the Recycle Bin (recoverable), never a permanent delete."""
    op = _ShFileOp()
    op.wFunc = FO_DELETE
    op.pFrom = str(path) + "\0"
    op.fFlags = FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT
    result = ctypes.windll.shell32.SHFileOperationW(ctypes.byref(op))
    if result != 0 or op.fAnyOperationsAborted:
        raise OSError(f"could not move to the Recycle Bin (code {result})")


class FileOps:
    name = "file_ops"
    description = ("Manage files and folders anywhere on this PC. action: 'list' (folder contents), 'copy' (path to dest), "
                   "'move' (path to dest, also renames), 'recycle' (send path to the Recycle Bin, recoverable). "
                   "Windows and program folders, drive roots and credential stores are refused. "
                   "copy and move never replace an existing file unless overwrite is true.")
    parameters = {
        "type": "object",
        "properties": {
            "action": {"type": "string", "enum": ["list", "copy", "move", "recycle"]},
            "path": {"type": "string", "description": "File or folder to act on."},
            "dest": {"type": "string", "description": "Destination path for copy and move."},
            "overwrite": {"type": "boolean", "description": "Replace the destination if it exists."},
        },
        "required": ["action", "path"],
        "additionalProperties": False,
    }
    risk = Risk.CHANGE

    def run(self, args: dict[str, Any]) -> dict[str, Any]:
        action = str(args.get("action", "")).lower()
        raw = str(args.get("path", "")).strip()
        if not raw:
            return {"ok": False, "error": "path must not be empty"}
        src = paths.resolve(raw)
        try:
            if action == "list":
                return self._list(src)
            if action == "recycle":
                return self._recycle(src)
            if action in ("copy", "move"):
                return self._transfer(action, src, str(args.get("dest", "")).strip(), bool(args.get("overwrite")))
        except Exception as e:
            return {"ok": False, "error": str(e)}
        return {"ok": False, "error": "action must be list, copy, move or recycle"}

    @staticmethod
    def _list(folder: Path) -> dict[str, Any]:
        if (why := paths.refusal(folder, write=False)):
            return {"ok": False, "error": f"refused: {why}"}
        if not folder.is_dir():
            return {"ok": False, "error": f"not a folder: {folder}"}
        entries = []
        for p in sorted(folder.iterdir(), key=lambda q: (not q.is_dir(), q.name.lower())):
            if paths.is_secret(p):
                continue
            try:
                size = None if p.is_dir() else p.stat().st_size
            except OSError:
                size = None
            entries.append({"name": p.name + ("/" if p.is_dir() else ""), "bytes": size})
            if len(entries) >= MAX_ENTRIES:
                break
        return {"ok": True, "folder": str(folder), "entries": entries, "truncated": len(entries) >= MAX_ENTRIES,
                "summary": f"Listed {len(entries)} items in `{folder.name or folder}`"}

    @staticmethod
    def _recycle(target: Path) -> dict[str, Any]:
        if (why := paths.refusal(target, write=True)):
            return {"ok": False, "error": f"refused: {why}"}
        if not target.exists():
            return {"ok": False, "error": f"not found: {target}"}
        send_to_recycle_bin(target)
        return {"ok": True, "recycled": str(target), "summary": f"Moved `{target.name}` to the Recycle Bin"}

    @staticmethod
    def _transfer(action: str, src: Path, dest_raw: str, overwrite: bool) -> dict[str, Any]:
        if not dest_raw:
            return {"ok": False, "error": "dest must not be empty"}
        dest = paths.resolve(dest_raw)
        if (why := paths.refusal(src, write=(action == "move"))) or (why := paths.refusal(dest, write=True)):
            return {"ok": False, "error": f"refused: {why}"}
        if not src.exists():
            return {"ok": False, "error": f"not found: {src}"}
        if dest.is_dir():
            dest = dest / src.name
            if (why := paths.refusal(dest, write=True)):
                return {"ok": False, "error": f"refused: {why}"}
        if dest.exists():
            if not overwrite:
                return {"ok": False, "error": f"{dest} already exists; set overwrite to true to replace it"}
            if dest.is_dir():
                return {"ok": False, "error": "overwriting a folder is not supported"}
        dest.parent.mkdir(parents=True, exist_ok=True)
        if action == "copy":
            shutil.copytree(src, dest, dirs_exist_ok=overwrite) if src.is_dir() else shutil.copy2(src, dest)
        else:
            if dest.exists():
                os.replace(src, dest)
            else:
                shutil.move(str(src), str(dest))
        return {"ok": True, "from": str(src), "to": str(dest),
                "summary": f"{'Copied' if action == 'copy' else 'Moved'} `{src.name}` to `{dest.parent}`"}
