"""Everything the UI does outside a voice session: the first-run setup, the model lists and the model choice."""
from __future__ import annotations

from typing import Any

from .. import logsetup
from ..memory.store import MemoryStore
from ..models import Choice, ModelCatalog, resolve, transport_kind
from ..policy.store import Policy, SetupStore

log = logsetup.get("control")
ROLES = ("voice", "backend", "code", "checker")
VERSION = "0.3.0"


class Controller:
    def __init__(self, store: SetupStore, catalog: ModelCatalog, env_overrides: dict[str, str], facts: dict[str, Any],
                 memory: MemoryStore | None = None):
        self.store, self.catalog, self._env, self._facts = store, catalog, env_overrides, facts
        self.memory = memory
        self.tasks: Any = None        # the TaskManager, set once it exists (it needs this controller's model choice)

    async def choice(self, force: bool = False) -> Choice:
        cat = await self.catalog.get(force)
        saved = {r: self.store.choice(r) for r in ROLES}
        return resolve(cat, saved, self._env)

    async def state(self, force: bool = False) -> dict[str, Any]:
        cat = await self.catalog.get(force)
        chosen = await self.choice()
        models = {
            "voice": {"selected": chosen.voice, "options": cat.voice, "transport": transport_kind(chosen.voice) if chosen.voice else ""},
            "backend": {"selected": chosen.backend, "options": cat.chat},
            "code": {"selected": chosen.code, "options": cat.chat},
            "checker": {"selected": chosen.checker, "options": cat.chat},
        }
        return {
            "type": "state",
            "setup": self.store.is_setup,
            "policy": self.store.policy.as_dict(),
            "models": models,
            "providers": cat.providers,
            "others": {k: v[:60] for k, v in cat.others.items()},
            "keys": self.catalog.key_presence(),
            "problems": list(chosen.problems),
            "options": self.store.options(),
            "transcribe": chosen.transcribe,
            "memory": self._memory_state(),
            "work": self.tasks.snapshot() if self.tasks else {"running": None, "voice_busy": False, "queue": []},
            "data_dir": str(self.store.directory),
            "version": VERSION,
            **self._facts,
        }

    def _memory_state(self) -> dict[str, Any]:
        m = self.memory
        if m is None:
            return {}
        return {
            "counts": m.counts(),
            "routines": [{"name": r.name, "task": r.task[:120], "steps": len(r.steps), "runs": r.runs or 0} for r in m.routines()],
            "app_notes": m.app_notes(),
            "tools": [{"name": t["name"], "description": str(t["description"])[:160]} for t in m.saved_tools()],
            "interrupted": ({"text": str(i["text"])[:200], "steps": len(i.get("steps") or [])}
                            if (i := m.interrupted()) else None),
        }

    def set_options(self, msg: dict[str, Any]) -> dict[str, bool]:
        return self.store.set_options({k: v for k, v in msg.items() if isinstance(v, bool)})

    def reset_memory(self, expect: Any) -> dict[str, Any]:
        """Deletes the history and the per-app notes, but only if what is there is what the owner was just told
        would go (the counts in the warning). Routines and saved tools stay."""
        if self.memory is None:
            return {"ok": False, "error": "memory is not available"}
        now = {"history": self.memory.history_count(), "app_notes": self.memory.app_note_count()}
        def same(key: str) -> bool:
            try:
                return int(expect[key]) == now[key]
            except (KeyError, TypeError, ValueError):
                return False

        if not isinstance(expect, dict) or not all(same(k) for k in now):
            return {"ok": False, "stale": True, "counts": now, "error": "Something changed since the warning; check the new numbers."}
        gone = self.memory.reset()
        log.info("memory reset: %s", gone)
        return {"ok": True, "deleted": gone}

    def apply_setup(self, raw: Any) -> Policy:
        policy = Policy.from_dict(raw if isinstance(raw, dict) else {})
        self.store.complete_setup(policy)
        return policy

    async def set_models(self, msg: dict[str, Any]) -> list[str]:
        """Saves the choices the provider actually offers; returns what was rejected."""
        cat = await self.catalog.get()
        offered = {"voice": cat.voice, "backend": cat.chat, "code": cat.chat, "checker": cat.chat}
        rejected = []
        for role in ROLES:
            value = str(msg.get(role) or "")
            if not value:
                continue
            if value in offered[role]:
                self.store.set_choice(role, value)
            else:
                rejected.append(role)
                log.warning("rejected %s model %r: not in the provider's live list", role, value[:60])
        return rejected
