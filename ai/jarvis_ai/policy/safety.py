"""The safety gate, enforced in code below the model. Order:

1. Hard deny: destructive commands, input into shells / system dialogs / password managers, typing a
   destructive command, system shortcuts that leave the app, protected paths. Always refused, whatever the policy.
2. Policy chosen once at setup: consequential actions, shell commands, sandboxed code and screen reading are
   allowed or SKIPPED. Jarvis never asks during a task.
"""
from __future__ import annotations

import os
import re
from dataclasses import dataclass
from typing import Any

from .store import Policy

ALLOW, DENY, SKIP = "allow", "deny", "skip"


@dataclass(frozen=True)
class Verdict:
    kind: str
    reason: str = ""


_ALLOW = Verdict(ALLOW)

_DENY_TEXT = re.compile(
    r"\brm\s+-[a-z]*[rf]|\bsudo\b|\bmkfs\b|\bdd\s+if=|"
    r"\bformat(\.com)?\s+[a-z]:|\bdiskpart\b|\b(del|erase)\s+(/[a-z]\s+)*[a-z]:\\|\b(rd|rmdir)\s+/s|"
    r"\bshutdown\b|\bstop-computer\b|\brestart-computer\b|\bbcdedit\b|\bvssadmin\b|\bwbadmin\b|"
    r"\breg(\.exe)?\s+delete\b|\bremove-item\b.*-recurse.*([a-z]:\\|~)|\bset-mppreference\b|\bdisable(-|\s)?(windows)?defender|"
    r"\b(iex|invoke-expression)\b|-enc(odedcommand)?\s|\bcipher\s+/w|\bclear-disk\b|\bformat-volume\b|\btakeown\b|\bicacls\b.*/grant|"
    r"\bnet\s+user\b.*/add|\bcertutil\b.*-urlcache|\bschtasks\b.*/create|\bbitsadmin\b",
    re.IGNORECASE,
)

_RISKY_NAME = re.compile(
    r"\b(send|reply all|forward|delete|remove|discard|erase|empty (recycle|trash)|pay|payment|purchase|buy|checkout|"
    r"check out|place order|order now|subscribe|submit|post|publish|tweet|transfer|withdraw|uninstall|install|format|"
    r"reset|deactivate|close account|sign out|log ?out|merge|deploy)\b", re.IGNORECASE)

_MESSAGE_FIELD = re.compile(r"\b(message|reply|comment|chat|post|tweet|email|e-mail|compose|to|subject|write)\b", re.IGNORECASE)

# Shortcuts that close a window, send a message or reach the system.
_CLOSE_KEYS = [{"alt", "f4"}, {"ctrl", "w"}, {"ctrl", "q"}, {"ctrl", "shift", "w"}]
_SEND_KEYS = [{"ctrl", "enter"}, {"alt", "s"}]


def deny_typed(text: str) -> str | None:
    return "the text contains a destructive system command" if _DENY_TEXT.search(text or "") else None


def _combo(args: dict[str, Any]) -> set[str]:
    return {str(args.get("key", "")).strip().lower(), *(str(m).strip().lower() for m in args.get("modifiers") or [])}


def assess(tool: Any, args: dict[str, Any], policy: Policy) -> Verdict:
    name = getattr(tool, "name", "")

    # ---- hard denials -------------------------------------------------------------------------------
    if name == "run_shell_command" and (r := deny_typed(str(args.get("command", "")))):
        return Verdict(DENY, r)
    if name == "type_in_window" and (r := deny_typed(str(args.get("text", "")))):
        return Verdict(DENY, r)

    # ---- policy chosen once at setup ----------------------------------------------------------------
    def need(allowed: bool, what: str) -> Verdict:
        return _ALLOW if allowed else Verdict(SKIP, f"it {what}, and setup did not allow that")

    if name == "run_shell_command":
        return need(policy.allow_commands, "runs a shell command on this PC")
    if name in ("run_code", "create_tool") or getattr(tool, "dynamic", False):
        return need(policy.allow_code, "runs model-written code in the sandbox")
    if name == "read_screen":
        return need(policy.allow_screen, "reads the screen")
    if name == "clipboard" and str(args.get("action", "")).lower() == "get":
        return need(policy.allow_screen, "reads the clipboard")
    if name in ("click_in_window", "type_in_window") and str(args.get("find_text", "")).strip() and not policy.allow_screen:
        return Verdict(SKIP, "it locates its target by reading the screen, and setup did not allow screen reading")

    consequential = ""
    if name == "manage_window" and str(args.get("action", "")).lower() == "close":
        consequential = "closes a window (unsaved work could be lost)"
    elif name == "file_ops":
        action = str(args.get("action", "")).lower()
        if action == "recycle":
            consequential = "deletes (recycles) a file or folder"
        elif action in ("copy", "move") and args.get("overwrite"):
            consequential = f"{action}s over an existing file"
    elif name == "write_system_file" and os.path.exists(os.path.expandvars(os.path.expanduser(str(args.get("path", ""))))):
        consequential = "overwrites an existing file"
    elif name == "press_key_in_window":
        combo = _combo(args)
        if any(combo == c for c in _CLOSE_KEYS):
            consequential = "closes a window or tab (unsaved work could be lost)"
        elif any(combo == c for c in _SEND_KEYS):
            consequential = "probably sends a message"
        elif combo == {"shift", "delete"}:
            consequential = "deletes files"
    elif name == "click_in_window":
        label = str(args.get("find_text", ""))
        if label and _RISKY_NAME.search(label):
            consequential = f'clicks "{label[:50]}"'
    elif name == "type_in_window" and args.get("press_enter"):
        label = str(args.get("find_text", ""))
        if label and _MESSAGE_FIELD.search(label) and "search" not in label.lower():
            consequential = f'submits "{label[:40]}"'
    if consequential:
        return need(policy.allow_consequential, consequential)
    return _ALLOW
