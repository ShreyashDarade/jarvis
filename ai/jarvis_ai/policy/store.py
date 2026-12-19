"""The one-time setup policy and the user's model choices, persisted outside the repo.

RULE (one-time permissions): what Jarvis may do is decided exactly once, on the first-run setup screen, and
saved here. After that Jarvis never asks again: no approval prompt for any action. Whatever the policy
disallows is skipped and logged. Running setup again from the UI is the only way to change it.
"""
from __future__ import annotations

import json
import os
import threading
import time
from dataclasses import asdict, dataclass, fields
from pathlib import Path
from typing import Any

from .. import logsetup

log = logsetup.get("policy")
VERSION = 1

# Preferences, not permissions: they never add a prompt and never widen what setup allowed.
OPTION_DEFAULTS: dict[str, bool] = {
    "risk_check": True,     # a small checker model rates consequential steps against the request
    "keep_history": True,   # write finished requests to the history file
}


@dataclass(frozen=True)
class Policy:
    allow_consequential: bool = False   # send, delete/recycle, close windows, install, overwrite
    allow_commands: bool = False        # run PowerShell commands the model writes
    allow_code: bool = False            # run model-written code in the Docker sandbox
    allow_screen: bool = False          # read the screen (OCR / controls) and the clipboard

    @classmethod
    def from_dict(cls, data: dict[str, Any] | None) -> "Policy":
        data = data or {}
        return cls(**{f.name: bool(data.get(f.name, False)) for f in fields(cls)})

    def as_dict(self) -> dict[str, bool]:
        return asdict(self)


class SetupStore:
    """Holds `setup` (when the one-time choice was made), the policy, and the chosen models."""

    def __init__(self, directory: Path):
        self._dir = Path(directory)
        self._path = self._dir / "settings.json"
        self._lock = threading.Lock()
        self._data: dict[str, Any] = {}
        self._load()

    def _load(self) -> None:
        try:
            self._data = json.loads(self._path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            self._data = {}
        except (OSError, ValueError) as e:
            log.error("settings unreadable (%s); treating as first run", e)
            self._data = {}

    def _save(self) -> None:
        self._dir.mkdir(parents=True, exist_ok=True)
        tmp = self._path.with_suffix(".tmp")
        tmp.write_text(json.dumps(self._data, indent=2), encoding="utf-8")
        os.replace(tmp, self._path)

    @property
    def path(self) -> Path:
        return self._path

    @property
    def is_setup(self) -> bool:
        return bool(self._data.get("setup"))

    @property
    def policy(self) -> Policy:
        return Policy.from_dict(self._data.get("policy"))

    def complete_setup(self, policy: Policy) -> None:
        with self._lock:
            self._data["policy"] = policy.as_dict()
            self._data["setup"] = {"at": time.strftime("%Y-%m-%d %H:%M:%S"), "version": VERSION}
            self._save()
        log.info("setup saved: %s", policy.as_dict())

    def choice(self, role: str) -> str:
        return str(self._data.get("models", {}).get(role, ""))

    def set_choice(self, role: str, model: str) -> None:
        with self._lock:
            self._data.setdefault("models", {})[role] = model
            self._save()
        log.info("model choice: %s=%s", role, model)

    # ---- options (the settings toggles) ------------------------------------------------------------
    def options(self) -> dict[str, bool]:
        saved = self._data.get("options", {})
        return {k: bool(saved.get(k, default)) for k, default in OPTION_DEFAULTS.items()}

    def option(self, key: str) -> bool:
        return self.options()[key]

    def set_options(self, values: dict[str, Any]) -> dict[str, bool]:
        """Saves the known toggles found in `values`; anything else is ignored."""
        with self._lock:
            saved = self._data.setdefault("options", {})
            for key in OPTION_DEFAULTS:
                if key in values:
                    saved[key] = bool(values[key])
            self._save()
        log.info("options: %s", self.options())
        return self.options()

    @property
    def directory(self) -> Path:
        return self._dir
