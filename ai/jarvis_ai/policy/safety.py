"""The safety gate, enforced in code below the model. Order:

1. Hard deny: destructive commands, input into shells / system dialogs / password managers, typing a
   destructive command, system shortcuts that leave the app, protected paths. Always refused, whatever the policy.
2. Policy chosen once at setup: consequential actions, shell commands, sandboxed code and screen reading are
   allowed or SKIPPED. Jarvis never asks during a task.
"""
from __future__ import annotations

import os
import re
import unicodedata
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


def hidden_char(ch: str) -> bool:
    """Control codes other than line break, tab and carriage return, and the invisible direction and
    zero-width marks that can hide what a text really says."""
    cp = ord(ch)
    if ch in "\n\t\r":
        return False
    return (unicodedata.category(ch) == "Cc") or 0x200B <= cp <= 0x200F or 0x202A <= cp <= 0x202E \
        or 0x2066 <= cp <= 0x2069 or cp == 0xFEFF


def hidden_char_reason(text: str) -> str | None:
    for ch in text or "":
        if hidden_char(ch):
            return (f"the text holds a hidden or control character (U+{ord(ch):04X}); Jarvis types only visible "
                    "text, line breaks and tabs")
    return None


def deny_typed(text: str) -> str | None:
    if (reason := hidden_char_reason(text)) is not None:
        return reason
    return "the text contains a destructive system command" if _DENY_TEXT.search(text or "") else None


def _combo(args: dict[str, Any]) -> set[str]:
    return {str(args.get("key", "")).strip().lower(), *(str(m).strip().lower() for m in args.get("modifiers") or [])}


def consequential_reason(name: str, args: dict[str, Any]) -> str:
    """Why a call is consequential (sends, deletes, pays, closes, overwrites), or an empty string."""
    if name == "manage_window" and str(args.get("action", "")).lower() == "close":
        return "closes a window (unsaved work could be lost)"
    if name == "file_ops":
        action = str(args.get("action", "")).lower()
        if action == "recycle":
            return "deletes (recycles) a file or folder"
        if action in ("copy", "move") and args.get("overwrite"):
            return f"{action}s over an existing file"
    elif name == "write_system_file" and os.path.exists(os.path.expandvars(os.path.expanduser(str(args.get("path", ""))))):
        return "overwrites an existing file"
    elif name == "press_key_in_window":
        combo = _combo(args)
        if any(combo == c for c in _CLOSE_KEYS):
            return "closes a window or tab (unsaved work could be lost)"
        if any(combo == c for c in _SEND_KEYS):
            return "probably sends a message"
        if combo == {"shift", "delete"}:
            return "deletes files"
    elif name == "click_in_window":
        label = str(args.get("find_text", ""))
        if label and _RISKY_NAME.search(label):
            return f'clicks "{label[:50]}"'
    elif name == "type_in_window" and args.get("press_enter"):
        label = str(args.get("find_text", ""))
        if label and _MESSAGE_FIELD.search(label) and "search" not in label.lower():
            return f'submits "{label[:40]}"'
    return ""


def checker_subject(tool: Any, args: dict[str, Any]) -> str:
    """What the small checker model should rate before the call runs: consequential steps and anything that
    runs a command or code. Empty means the call is not rated."""
    name = getattr(tool, "name", "")
    if name == "run_shell_command":
        return f"run the shell command: {str(args.get('command', ''))[:300]}"
    if name == "run_code" or getattr(tool, "dynamic", False):
        return f"run {'code' if name == 'run_code' else 'the saved tool ' + name} in the sandbox"
    if name == "create_tool":
        return ""
    if reason := consequential_reason(name, args):
        extra = f" (text: {str(args.get('text', ''))[:200]!r})" if name == "type_in_window" and args.get("text") else ""
        window = str(args.get("window_title", ""))
        target = f" in the window \"{window[:60]}\"" if window else ""
        path = f" {str(args.get('path') or args.get('source') or '')[:120]}" if name in ("file_ops", "write_system_file") else ""
        return f"{name.replace('_', ' ')}{path}{target}: it {reason}{extra}"
    return ""


# ---- words that stop the running work ------------------------------------------------------------------
_STOP = {
    "stop", "stop it", "stop now", "stop that", "please stop", "stop please", "cancel", "cancel that", "cancel it",
    "jarvis stop", "stop jarvis", "abort", "halt", "never mind", "nevermind", "forget it",
}


def is_stop(text: str) -> bool:
    """Typed or spoken words that stop the running work ('stop', 'cancel that', 'never mind') instead of
    becoming a request."""
    t = "".join(c for c in (text or "").lower() if c.isalnum() or c.isspace())
    return " ".join(t.split()) in _STOP


_QUEUE_PREFIXES = ("and then ", "after that, ", "after that ", "afterwards ", "then ", "next, ", "next ", "queue ")


def queued_words(text: str) -> str | None:
    """'then open Excel', 'after that ...': words meant for after the running work. Returns the request
    without the lead-in, or None if it does not start with one."""
    t = (text or "").strip()
    low = t.lower()
    for prefix in _QUEUE_PREFIXES:
        if low.startswith(prefix):
            rest = t[len(prefix):].strip()
            return rest or None
    return None


def is_enter(args: dict[str, Any]) -> bool:
    return _combo(args) in ({"enter"}, {"ctrl", "enter"})


def assess(tool: Any, args: dict[str, Any], policy: Policy, typed_since_click: str = "") -> Verdict:
    """`typed_since_click` is everything typed since the last click or Enter, so text typed in pieces is
    checked again as one when Enter submits it."""
    name = getattr(tool, "name", "")

    # ---- hard denials -------------------------------------------------------------------------------
    if name == "run_shell_command" and (r := deny_typed(str(args.get("command", "")))):
        return Verdict(DENY, r)
    if name == "type_in_window":
        text = str(args.get("text", ""))
        if r := deny_typed(text):
            return Verdict(DENY, r)
        if args.get("press_enter") and (r := deny_typed(typed_since_click + text)):
            return Verdict(DENY, f"not submitted: {r}")
    if name == "press_key_in_window" and typed_since_click and is_enter(args) and (r := deny_typed(typed_since_click)):
        return Verdict(DENY, f"not submitted: {r}")

    # ---- policy chosen once at setup ----------------------------------------------------------------
    def need(allowed: bool, what: str) -> Verdict:
        return _ALLOW if allowed else Verdict(SKIP, f"it {what}, and setup did not allow that")

    if name == "run_shell_command":
        return need(policy.allow_commands, "runs a shell command on this PC")
    if name in ("run_code", "create_tool") or getattr(tool, "dynamic", False):
        return need(policy.allow_code, "runs model-written code in the sandbox")
    if name in ("read_screen", "ocr_screen"):
        return need(policy.allow_screen, "reads the screen")
    if name == "clipboard" and str(args.get("action", "")).lower() == "get":
        return need(policy.allow_screen, "reads the clipboard")
    if name in ("click_in_window", "type_in_window") and str(args.get("find_text", "")).strip() and not policy.allow_screen:
        return Verdict(SKIP, "it locates its target by reading the screen, and setup did not allow screen reading")

    if consequential := consequential_reason(name, args):
        return need(policy.allow_consequential, consequential)
    return _ALLOW
