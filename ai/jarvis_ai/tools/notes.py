"""Per-program notes the model can save. They are shown back to the model only while that program is in front
(the executor adds them to the result of focus_window / inspect_active_window)."""
from __future__ import annotations

from typing import Any

from ..domain.ports import Risk
from ..memory.store import MemoryStore


class SaveAppNote:
    name = "save_app_note"
    description = ("Save a short, durable note about one program, for example how to do something in it or where a "
                   "button lives, so you know it next time that program is in front. Only facts that will still be "
                   "true later; never passwords, keys or personal data.")
    parameters = {"type": "object", "properties": {
        "app": {"type": "string", "description": "The program, such as 'notepad' or 'chrome' (its process name without .exe)"},
        "note": {"type": "string", "maxLength": 300}},
        "required": ["app", "note"], "additionalProperties": False}
    risk = Risk.CHANGE

    def __init__(self, memory: MemoryStore):
        self._memory = memory

    def audit_args(self, args: dict[str, Any]) -> dict[str, Any]:
        return {"app": args.get("app"), "note_length": len(str(args.get("note", "")))}

    def run(self, args: dict[str, Any]) -> dict[str, Any]:
        try:
            app, count = self._memory.add_app_note(str(args.get("app", "")), str(args.get("note", "")))
        except ValueError as e:
            return {"ok": False, "error": str(e)}
        return {"ok": True, "app": app, "notes_for_app": count, "summary": f"Saved a note for {app}"}
