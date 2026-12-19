"""Jarvis as an MCP server over stdio: `python -m jarvis_ai.mcp`.

Other agents (Claude Code, editors) start this as a program; it relays their requests to the Jarvis that is already
running (the gateway starts the AI service, which writes its address to `runtime.json` in the state folder). The
request runs under the same one-time setup policy, safety gate and checker as one typed in the window; there is no
approval step anywhere.

Tools: jarvis_do (run a request), jarvis_status, jarvis_stop, jarvis_history.
Plain newline-delimited JSON-RPC 2.0, no dependency beyond `websockets`.
"""
from __future__ import annotations

import asyncio
import json
import os
import sys
import uuid
from pathlib import Path
from typing import Any
from urllib.parse import quote

import websockets

from .config import default_state_dir

PROTOCOL = "2025-06-18"
VERSION = "0.3.0"

TOOLS = [
    {"name": "jarvis_do",
     "description": "Ask Jarvis to do a request on this Windows PC (it opens apps, works with windows, files, the "
                    "clipboard and the screen). Waits for the result unless wait_seconds is 0. If Jarvis is busy the "
                    "request is queued.",
     "inputSchema": {"type": "object", "properties": {
         "task": {"type": "string", "description": "What to do, in plain words"},
         "wait_seconds": {"type": "integer", "minimum": 0, "maximum": 600,
                          "description": "How long to wait for the result (default 180)"}}, "required": ["task"]}},
    {"name": "jarvis_status", "description": "What Jarvis is doing now: running request, queue, chosen models, options.",
     "inputSchema": {"type": "object", "properties": {}}},
    {"name": "jarvis_stop", "description": "Stop the running request, the voice assistant's work in flight, and the queue.",
     "inputSchema": {"type": "object", "properties": {}}},
    {"name": "jarvis_history", "description": "Recent requests with their outcomes.",
     "inputSchema": {"type": "object", "properties": {"query": {"type": "string"}, "limit": {"type": "integer"}}}},
]


def state_dir() -> Path:
    env = os.environ.get("JARVIS_STATE_DIR")
    return Path(env) if env else default_state_dir()


def runtime_url() -> str | None:
    try:
        info = json.loads((state_dir() / "runtime.json").read_text(encoding="utf-8"))
        return f"ws://127.0.0.1:{int(info['port'])}/?secret={quote(str(info['secret']))}"
    except (OSError, ValueError, KeyError):
        return None


async def relay(op: str, **fields: Any) -> tuple[str, bool]:
    """One operation on the running Jarvis. Returns (text, is_error)."""
    url = runtime_url()
    if url is None:
        return "Jarvis is not running; start it with start.ps1 first.", True
    rid = uuid.uuid4().hex[:8]
    patience = float(fields.get("wait", 0) or 0) + 30
    try:
        async with websockets.connect(url, max_size=4 << 20, open_timeout=5) as ws:
            await ws.send(json.dumps({"type": "mcp", "id": rid, "op": op, **fields}))
            async with asyncio.timeout(patience):
                async for raw in ws:
                    msg = json.loads(raw)
                    if msg.get("type") == "mcp_result" and msg.get("id") == rid:
                        return str(msg.get("text", "")), bool(msg.get("error"))
    except (OSError, websockets.WebSocketException):
        return "Jarvis is not running; start it with start.ps1 first.", True
    except TimeoutError:
        return "Jarvis did not answer in time.", True
    return "Jarvis closed the connection without an answer.", True


def _text(t: str, error: bool = False) -> dict[str, Any]:
    return {"content": [{"type": "text", "text": t}], "isError": error}


async def call_tool(name: str, args: dict[str, Any]) -> dict[str, Any]:
    if name == "jarvis_do":
        task = str(args.get("task", "")).strip()
        if not task:
            return _text("task is empty", True)
        wait = args.get("wait_seconds", 180)
        return _text(*await relay("do", task=task, wait=180 if wait is None else int(wait)))
    if name == "jarvis_status":
        return _text(*await relay("status"))
    if name == "jarvis_stop":
        return _text(*await relay("stop"))
    if name == "jarvis_history":
        return _text(*await relay("history", query=str(args.get("query", "")), limit=int(args.get("limit", 10) or 10)))
    return _text(f"unknown tool {name}", True)


async def handle(msg: dict[str, Any]) -> dict[str, Any] | None:
    """One JSON-RPC message. None for notifications (no reply)."""
    if "id" not in msg:
        return None
    method, mid = str(msg.get("method", "")), msg["id"]
    if method == "initialize":
        result: Any = {"protocolVersion": (msg.get("params") or {}).get("protocolVersion") or PROTOCOL,
                       "capabilities": {"tools": {"listChanged": False}},
                       "serverInfo": {"name": "jarvis", "title": "Jarvis for Windows", "version": VERSION},
                       "instructions": "Jarvis operates this Windows PC for its owner. Use jarvis_do with a plain-language "
                                       "request; it answers with what it did."}
    elif method == "ping":
        result = {}
    elif method == "tools/list":
        result = {"tools": TOOLS}
    elif method == "tools/call":
        params = msg.get("params") or {}
        result = await call_tool(str(params.get("name", "")), params.get("arguments") or {})
    else:
        return {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": f"unknown method {method}"}}
    return {"jsonrpc": "2.0", "id": mid, "result": result}


async def serve() -> None:
    loop = asyncio.get_running_loop()
    while True:
        line = await loop.run_in_executor(None, sys.stdin.readline)
        if not line:
            return
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except ValueError:
            print(json.dumps({"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "parse error"}}), flush=True)
            continue
        reply = await handle(msg)
        if reply is not None:
            print(json.dumps(reply), flush=True)


def main() -> None:
    try:
        sys.stdin.reconfigure(encoding="utf-8")
        sys.stdout.reconfigure(encoding="utf-8")
    except (AttributeError, ValueError):
        pass
    asyncio.run(serve())


if __name__ == "__main__":
    main()
