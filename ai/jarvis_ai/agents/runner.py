import json
from typing import Any, Awaitable, Callable

from ..domain.ports import AuditLog, ModelClient, ToolInvoker
from ..tools.registry import ToolRegistry
from .catalog import AgentSpec

MAX_STEPS = 8
MAX_TOOL_OUTPUT = 8000


def _text(output: list[dict[str, Any]]) -> str:
    parts = []
    for item in output:
        if item.get("type") == "message":
            parts += [c.get("text", "") for c in item.get("content", []) if c.get("type") == "output_text"]
    return "".join(parts)


class AgentRunner:
    """Runs one agent to completion: model call, tool calls through the invoker, repeat."""

    def __init__(self, client: ModelClient, invoker: ToolInvoker, registry: ToolRegistry, audit: AuditLog):
        self._client, self._invoker, self._registry, self._audit = client, invoker, registry, audit

    async def run(self, spec: AgentSpec, task: str) -> str:
        return (await self.run_task(spec, task))[0]

    async def run_task(self, spec: AgentSpec, task: str, max_steps: int = MAX_STEPS,
                       observer: Callable[[dict[str, Any]], Awaitable[None]] | None = None,
                       on_round: Callable[[], None] | None = None) -> tuple[str, bool]:
        """Runs the agent; returns (answer, finished). `observer` sees every tool call and result as events shaped
        like the voice session's tool_call / tool_result; `on_round` fires once per model call."""
        self._audit.record("agent_start", agent=spec.name, model=spec.model)
        items: list[dict[str, Any]] = [{"role": "user", "content": task}]
        for _ in range(max_steps):
            if on_round:
                on_round()
            # Re-read the schemas every step so tools created mid-run become available.
            tools = self._registry.schemas(spec.tool_names, include_dynamic=spec.include_dynamic)
            response = await self._client.create(spec.model, spec.instructions, items, tools)
            output = response.get("output", [])
            items += output
            calls = [o for o in output if o.get("type") == "function_call"]
            if not calls:
                self._audit.record("agent_end", agent=spec.name, steps=len(items))
                return _text(output) or "(no answer)", True
            for call in calls:
                allowed = {t["name"] for t in tools}
                if call["name"] not in allowed:
                    result: dict[str, Any] = {"ok": False, "error": f"tool {call['name']} not available to this agent"}
                else:
                    try:
                        args = json.loads(call.get("arguments") or "{}")
                    except json.JSONDecodeError:
                        args = {}
                    if observer:
                        await observer({"type": "tool_call", "tool": call["name"], "args": args})
                    result = await self._invoker.execute(call["name"], args)
                    if observer:
                        await observer({"type": "tool_result", "tool": call["name"], "ok": result.get("ok", False),
                                        "skipped": bool(result.get("skipped") or result.get("denied")),
                                        "error": str(result.get("error", ""))[:200], "summary": str(result.get("summary", ""))[:120]})
                items.append({"type": "function_call_output", "call_id": call["call_id"],
                              "output": json.dumps(result)[:MAX_TOOL_OUTPUT]})
        self._audit.record("agent_end", agent=spec.name, steps=len(items), stopped="step limit")
        return "Stopped: step limit reached before the task finished.", False
