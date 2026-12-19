import asyncio
import inspect
import time
from typing import Any

from .. import logsetup
from ..domain.ports import AuditLog
from ..memory.store import MemoryStore
from ..policy.safety import DENY, SKIP, assess, checker_subject, is_enter
from ..policy.store import SetupStore
from ..tools.registry import ToolRegistry
from .checker import Checker
from .turns import current_turn, replayable_call

log = logsetup.get("tools")

SKIP_ADVICE = ("Do not retry and do not ask the user for permission; say in one short sentence that it was skipped. "
               "The user can change this with Run setup again in the Jarvis window.")


class ToolExecutor:
    """Runs one tool call: look up, apply the safety gate and the one-time setup policy, let the small checker rate
    consequential steps, run, audit, and write the call down for history and routines.

    It never asks anyone. A call the policy disallows, or the checker rates 7/10 or worse, is skipped and a clear
    reason goes back to the model (and to the audit log and the log file); a hard-denied call is refused the same
    way."""

    def __init__(self, registry: ToolRegistry, store: SetupStore, audit: AuditLog,
                 memory: MemoryStore | None = None, checker: Checker | None = None):
        self._registry, self._store, self._audit = registry, store, audit
        self._memory, self._checker = memory, checker
        self._typed = ""                                   # typed since the last click or Enter
        self._windows: dict[str, tuple[str, str]] = {}     # window id -> (program, title), from focus/inspect results

    async def execute(self, name: str, args: dict[str, Any]) -> dict[str, Any]:
        tool = self._registry.get(name)
        if tool is None:
            log.warning("unknown tool %s", name)
            return {"ok": False, "error": f"unknown tool {name}"}
        if not isinstance(args, dict):
            args = {}

        # A tool may return a redacted representation for the durable logs (for example typed text).
        audit_args = tool.audit_args(args) if hasattr(tool, "audit_args") else args
        verdict = assess(tool, args, self._store.policy, self._typed) if self._store.is_setup else None
        if verdict is None:
            return self._finish(name, args, tool, self._skip(name, audit_args, "setup not completed",
                                                             "skipped: first-run setup has not been completed"))
        if verdict.kind == DENY:
            self._audit.record("tool_denied", tool=name, args=audit_args, reason=verdict.reason)
            log.warning("DENIED %s: %s", name, verdict.reason)
            return self._finish(name, args, tool, {
                "ok": False, "denied": True,
                "error": f"refused: {verdict.reason}. This is a safety rule, not a permission. Do not retry or work around it; tell the user briefly."})
        if verdict.kind == SKIP:
            return self._finish(name, args, tool, self._skip(
                name, audit_args, verdict.reason, f"skipped: {verdict.reason}. {SKIP_ADVICE}"))

        if (blocked := await self._risk(tool, name, args, audit_args)) is not None:
            return self._finish(name, args, tool, blocked)

        self._audit.record("tool_request", tool=name, args=audit_args)
        log.info("RUN %s args=%s", name, str(audit_args)[:300])
        started = time.monotonic()
        try:
            if inspect.iscoroutinefunction(tool.run):
                result = await tool.run(args)
            else:
                result = await asyncio.to_thread(tool.run, args)
        except asyncio.CancelledError:
            self._audit.record("tool_cancelled", tool=name)
            if (turn := current_turn.get()) is not None:
                turn.add_step(f"{name}: stopped by the owner", None)
            raise
        except Exception as e:  # tool failures go back to the model, they must not crash the session
            self._audit.record("tool_error", tool=name, error=str(e))
            log.exception("tool %s failed", name)
            return self._finish(name, args, tool, {"ok": False, "error": str(e)})
        self._audit.record("tool_result", tool=name, result=str(result)[:500])
        log.info("DONE %s ok=%s in %.0f ms: %s", name, result.get("ok"), (time.monotonic() - started) * 1000,
                 str(result.get("summary") or result.get("error") or "")[:160])
        return self._finish(name, args, tool, result)

    # ---- helpers -------------------------------------------------------------------------------------
    def _skip(self, name: str, audit_args: Any, reason: str, message: str) -> dict[str, Any]:
        self._audit.record("tool_skipped", tool=name, args=audit_args, reason=reason)
        log.info("SKIPPED %s: %s", name, reason)
        return {"ok": False, "skipped": True, "error": message}

    async def _risk(self, tool: Any, name: str, args: dict[str, Any], audit_args: Any) -> dict[str, Any] | None:
        """The checker rates consequential steps against the owner's request; 7/10 or more is skipped."""
        if self._checker is None or not self._checker.enabled or not (what := checker_subject(tool, args)):
            return None
        turn = current_turn.get()
        request = await turn.request_text() if turn else ""
        rating = await self._checker.rate(request, what)
        if rating is None or not rating.blocked:
            if rating is not None:
                self._audit.record("risk_check", tool=name, score=rating.score, model=rating.model, ms=rating.ms, outcome="allowed")
            return None
        self._audit.record("risk_check", tool=name, score=rating.score, model=rating.model, ms=rating.ms,
                           reason=rating.reason, outcome="skipped")
        return self._skip(name, audit_args, f"the checker rated it {rating.score}/10 risky ({rating.reason})",
                          f"skipped: the checker rated this step {rating.score}/10 risky ({rating.reason}) for what the owner asked. {SKIP_ADVICE}")

    def _finish(self, name: str, args: dict[str, Any], tool: Any, result: dict[str, Any]) -> dict[str, Any]:
        """Bookkeeping after every call: the typed-text tracker, window names, app notes, the turn's step list."""
        ok = bool(result.get("ok"))
        if ok:
            self._track_typing(name, args)
            self._learn_window(name, result)
            self._inject_notes(name, result)
        turn = current_turn.get()
        if turn is not None:
            line = self._step_line(name, result)
            call = None
            if ok and replayable_call(tool, name, args):
                app, title = self._windows.get(str(args.get("window_id", "")), ("", str(args.get("window_title", ""))))
                call = {"tool": name, "args": args, "app": app, "title": title}
            if name == "delegate_task":
                turn.replayable = False
            turn.add_step(line, call)
        return result

    @staticmethod
    def _step_line(name: str, result: dict[str, Any]) -> str:
        if result.get("ok"):
            return f"{name}: {str(result.get('summary') or 'ok')[:100]}"
        if result.get("skipped") or result.get("denied"):
            word = "skipped" if result.get("skipped") else "refused"
            return f"{name}: {word} - {str(result.get('error', ''))[:100]}"
        return f"{name}: failed - {str(result.get('error', ''))[:100]}"

    def _track_typing(self, name: str, args: dict[str, Any]) -> None:
        if name == "click_in_window":
            self._typed = ""
        elif name == "type_in_window":
            if args.get("find_text") or ("click_x" in args and "click_y" in args):
                self._typed = ""            # the call clicked into a field first
            self._typed = "" if args.get("press_enter") else (self._typed + str(args.get("text", "")))[-4000:]
        elif name == "press_key_in_window" and is_enter(args):
            self._typed = ""
        elif name in ("focus_window", "inspect_active_window"):
            self._typed = ""

    def _learn_window(self, name: str, result: dict[str, Any]) -> None:
        w = result.get("window")
        if name in ("focus_window", "inspect_active_window") and isinstance(w, dict) and w.get("id"):
            self._windows[str(w["id"])] = (str(w.get("app", "")), str(w.get("title", "")))

    def _inject_notes(self, name: str, result: dict[str, Any]) -> None:
        """The notes kept for a program are handed to the model when that program comes to the front."""
        w = result.get("window")
        if self._memory is None or name not in ("focus_window", "inspect_active_window") or not isinstance(w, dict):
            return
        if notes := self._memory.notes_for(str(w.get("app", ""))):
            result["app_notes"] = notes
            result["summary"] = f"{result.get('summary', '')} ({len(notes)} saved note(s) for this program)"
            log.info("app notes for %s: %d injected", w.get("app"), len(notes))
