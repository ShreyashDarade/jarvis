import asyncio
import inspect
import time
from typing import Any

from .. import logsetup
from ..domain.ports import AuditLog
from ..policy.safety import DENY, SKIP, assess
from ..policy.store import SetupStore
from ..tools.registry import ToolRegistry

log = logsetup.get("tools")


class ToolExecutor:
    """Runs one tool call: look up, apply the safety gate and the one-time setup policy, run, audit.

    It never asks anyone. A call the policy disallows is skipped and a clear reason goes back to the model
    (and to the audit log and the log file); a hard-denied call is refused the same way."""

    def __init__(self, registry: ToolRegistry, store: SetupStore, audit: AuditLog):
        self._registry, self._store, self._audit = registry, store, audit

    async def execute(self, name: str, args: dict[str, Any]) -> dict[str, Any]:
        tool = self._registry.get(name)
        if tool is None:
            log.warning("unknown tool %s", name)
            return {"ok": False, "error": f"unknown tool {name}"}

        # A tool may return a redacted representation for the durable logs (for example typed text).
        audit_args = tool.audit_args(args) if hasattr(tool, "audit_args") else args
        verdict = assess(tool, args, self._store.policy) if self._store.is_setup else None
        if verdict is None:
            self._audit.record("tool_skipped", tool=name, args=audit_args, reason="setup not completed")
            return {"ok": False, "skipped": True, "error": "skipped: first-run setup has not been completed"}
        if verdict.kind == DENY:
            self._audit.record("tool_denied", tool=name, args=audit_args, reason=verdict.reason)
            log.warning("DENIED %s: %s", name, verdict.reason)
            return {"ok": False, "denied": True,
                    "error": f"refused: {verdict.reason}. This is a safety rule, not a permission. Do not retry or work around it; tell the user briefly."}
        if verdict.kind == SKIP:
            self._audit.record("tool_skipped", tool=name, args=audit_args, reason=verdict.reason)
            log.info("SKIPPED %s: %s", name, verdict.reason)
            return {"ok": False, "skipped": True,
                    "error": f"skipped: {verdict.reason}. Do not retry and do not ask the user for permission; say in one short "
                             "sentence that it was skipped. The user can change this with Run setup again in the Jarvis window."}

        self._audit.record("tool_request", tool=name, args=audit_args)
        log.info("RUN %s args=%s", name, str(audit_args)[:300])
        started = time.monotonic()
        try:
            if inspect.iscoroutinefunction(tool.run):
                result = await tool.run(args)
            else:
                result = await asyncio.to_thread(tool.run, args)
        except Exception as e:  # tool failures go back to the model, they must not crash the session
            self._audit.record("tool_error", tool=name, error=str(e))
            log.exception("tool %s failed", name)
            return {"ok": False, "error": str(e)}
        self._audit.record("tool_result", tool=name, result=str(result)[:500])
        log.info("DONE %s ok=%s in %.0f ms: %s", name, result.get("ok"), (time.monotonic() - started) * 1000,
                 str(result.get("summary") or result.get("error") or "")[:160])
        return result
