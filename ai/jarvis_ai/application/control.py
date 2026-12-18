"""Everything the UI does outside a voice session: the first-run setup, the model lists and the model choice."""
from __future__ import annotations

from typing import Any

from .. import logsetup
from ..models import Choice, ModelCatalog, resolve, transport_kind
from ..policy.store import Policy, SetupStore

log = logsetup.get("control")
ROLES = ("voice", "backend", "code")


class Controller:
    def __init__(self, store: SetupStore, catalog: ModelCatalog, env_overrides: dict[str, str], facts: dict[str, Any]):
        self.store, self.catalog, self._env, self._facts = store, catalog, env_overrides, facts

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
            **self._facts,
        }

    def apply_setup(self, raw: Any) -> Policy:
        policy = Policy.from_dict(raw if isinstance(raw, dict) else {})
        self.store.complete_setup(policy)
        return policy

    async def set_models(self, msg: dict[str, Any]) -> list[str]:
        """Saves the choices the provider actually offers; returns what was rejected."""
        cat = await self.catalog.get()
        offered = {"voice": cat.voice, "backend": cat.chat, "code": cat.chat}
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
