"""Host shell execution tool. Gated by the one-time setup policy and the hard denies in policy/safety.py."""
from __future__ import annotations

import asyncio
from typing import Any

from ..domain.ports import Risk

MAX_OUTPUT = 8000


class RunShellCommand:
    name = "run_shell_command"
    description = (
        "Run a shell command (PowerShell) on the host Windows system and return its output. "
        "Destructive commands are always refused."
    )
    parameters = {
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": "The exact shell command line to run."}
        },
        "required": ["command"],
        "additionalProperties": False,
    }
    risk = Risk.CHANGE

    async def run(self, args: dict[str, Any]) -> dict[str, Any]:
        cmd = str(args.get("command", "")).strip()
        if not cmd:
            return {"ok": False, "error": "command must not be empty"}
        try:
            proc = await asyncio.create_subprocess_exec(
                "powershell.exe", "-NoProfile", "-NonInteractive", "-Command", cmd,
                stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
        except Exception as e:
            return {"ok": False, "error": f"command failed: {e}"}
        try:
            out, err = await asyncio.wait_for(proc.communicate(), timeout=60)
        except asyncio.TimeoutError:
            await _kill_tree(proc)
            return {"ok": False, "error": "command timed out after 60 seconds"}
        except asyncio.CancelledError:      # the owner said stop: end the command too, not just the wait for it
            await _kill_tree(proc)
            raise
        stdout = out.decode("utf-8", "replace")[:MAX_OUTPUT]
        stderr = err.decode("utf-8", "replace")[:MAX_OUTPUT]
        return {"ok": True, "exit_code": proc.returncode, "stdout": stdout, "stderr": stderr,
                "summary": f"Ran `{cmd[:50]}` (exit {proc.returncode})"}


async def _kill_tree(proc: "asyncio.subprocess.Process") -> None:
    """Ends the command and everything it started."""
    if proc.returncode is not None:
        return
    killer = await asyncio.create_subprocess_exec("taskkill", "/PID", str(proc.pid), "/T", "/F",
                                                  stdout=asyncio.subprocess.DEVNULL, stderr=asyncio.subprocess.DEVNULL)
    await killer.wait()
    await proc.wait()
