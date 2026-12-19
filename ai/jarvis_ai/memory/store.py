"""What Jarvis keeps between requests, all in the state folder (`%LOCALAPPDATA%\\Jarvis\\web`, or JARVIS_STATE_DIR):

- `history.jsonl`   one line per finished request: the words, what ran, the outcome, a replayable recipe.
- `routines.json`   requests the owner saved by name; replayed tool call by tool call without a model.
- `app_notes.json`  short notes per program, shown to the model only while that program is in front.
- `running.json`    the request in progress; if the AI service dies, the next start offers to resume it.
- `tools/*.json`    small scripts the model saved as named tools (they run only in the sandbox).

Everything written here goes through `scrub`, so nothing shaped like an API key is ever stored.
"""
from __future__ import annotations

import json
import os
import re
import threading
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

from .. import logsetup
from ..scrub import scrub

log = logsetup.get("memory")

MAX_NOTES_PER_APP = 20
MAX_NOTE_CHARS = 300
MAX_TOOLS = 20


def now_ms() -> int:
    return int(time.time() * 1000)


def norm(s: str) -> str:
    """Lower case, letters and digits only, single spaces: routine names and app names compare on this."""
    return " ".join("".join(c for c in s.lower() if c.isalnum() or c == " ").split())


@dataclass
class Entry:
    id: str
    ts: int
    text: str
    status: str                  # done | failed | stopped | interrupted
    summary: str = ""
    source: str = "voice"        # voice | ui | mcp | routine | resume
    turns: int = 0               # model rounds (typed requests)
    seconds: float = 0.0
    steps: list[str] = field(default_factory=list)     # what ran, one line each with its result
    recipe: list[dict[str, Any]] = field(default_factory=list)   # the successful tool calls, replayable


@dataclass
class Routine:
    name: str
    task: str                    # the words it was saved from; the model gets them if a step no longer works
    steps: list[dict[str, Any]]
    created: int = 0
    runs: int = 0


def _atomic_write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(text, encoding="utf-8")
    os.replace(tmp, path)


class MemoryStore:
    def __init__(self, directory: Path):
        self.dir = Path(directory)
        self._lock = threading.RLock()

    # ---- paths ---------------------------------------------------------------------------------------
    @property
    def history_path(self) -> Path: return self.dir / "history.jsonl"
    @property
    def routines_path(self) -> Path: return self.dir / "routines.json"
    @property
    def notes_path(self) -> Path: return self.dir / "app_notes.json"
    @property
    def running_path(self) -> Path: return self.dir / "running.json"
    @property
    def interrupted_path(self) -> Path: return self.dir / "interrupted.json"
    @property
    def tools_dir(self) -> Path: return self.dir / "tools"

    # ---- history -------------------------------------------------------------------------------------
    def record(self, e: Entry) -> None:
        line = scrub(json.dumps(asdict(e), ensure_ascii=False))
        with self._lock:
            self.dir.mkdir(parents=True, exist_ok=True)
            with self.history_path.open("a", encoding="utf-8") as f:
                f.write(line + "\n")

    def history(self, q: str = "", limit: int = 50) -> list[dict[str, Any]]:
        """Newest first; `q` filters by words in the request or its summary."""
        try:
            lines = self.history_path.read_text(encoding="utf-8").splitlines()
        except OSError:
            return []
        q = q.strip().lower()
        out: list[dict[str, Any]] = []
        for line in reversed(lines):
            try:
                e = json.loads(line)
            except ValueError:
                continue
            if q and q not in str(e.get("text", "")).lower() and q not in str(e.get("summary", "")).lower():
                continue
            out.append(e)
            if len(out) >= limit:
                break
        return out

    def find(self, entry_id: str) -> dict[str, Any] | None:
        return next((e for e in self.history("", 5000) if e.get("id") == entry_id), None)

    def history_count(self) -> int:
        try:
            return sum(1 for line in self.history_path.read_text(encoding="utf-8").splitlines() if line.strip())
        except OSError:
            return 0

    def clear_history(self) -> None:
        with self._lock:
            self.history_path.unlink(missing_ok=True)

    # ---- routines ------------------------------------------------------------------------------------
    def routines(self) -> list[Routine]:
        try:
            raw = json.loads(self.routines_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return []
        return [Routine(**{k: r.get(k) for k in ("name", "task", "steps", "created", "runs") if k in r}) for r in raw
                if isinstance(r, dict) and r.get("name")]

    def _save_routines(self, items: list[Routine]) -> None:
        _atomic_write(self.routines_path, scrub(json.dumps([asdict(r) for r in items], indent=2, ensure_ascii=False)))

    def save_routine(self, name: str, task: str, steps: list[dict[str, Any]]) -> Routine:
        name = name.strip()
        if not name or len(name) > 60:
            raise ValueError("give the routine a name of 1 to 60 characters")
        if not steps:
            raise ValueError("that request has no steps that can be replayed")
        with self._lock:
            items = [r for r in self.routines() if norm(r.name) != norm(name)]
            r = Routine(name, task, steps, now_ms(), 0)
            items.append(r)
            self._save_routines(items)
        return r

    def delete_routine(self, name: str) -> bool:
        with self._lock:
            items = self.routines()
            kept = [r for r in items if norm(r.name) != norm(name)]
            self._save_routines(kept)
            return len(kept) != len(items)

    def count_run(self, name: str) -> None:
        with self._lock:
            items = self.routines()
            for r in items:
                if norm(r.name) == norm(name):
                    r.runs = (r.runs or 0) + 1
            self._save_routines(items)

    def match_routine(self, text: str) -> Routine | None:
        """'run morning setup', 'routine morning setup' or just 'morning setup' when that is a saved name."""
        t = norm(text)
        for prefix in ("run routine ", "routine ", "run the ", "run ", "do "):
            if t.startswith(prefix):
                t = t[len(prefix):]
                break
        t = t.removesuffix(" routine")
        return next((r for r in self.routines() if norm(r.name) == t), None)

    # ---- notes per app -------------------------------------------------------------------------------
    def app_notes(self) -> dict[str, list[str]]:
        try:
            data = json.loads(self.notes_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return {}
        return {k: [str(n) for n in v] for k, v in data.items() if isinstance(v, list) and v}

    def notes_for(self, app: str) -> list[str]:
        key = norm(app.removesuffix(".exe"))
        return self.app_notes().get(key, [])

    def add_app_note(self, app: str, note: str) -> tuple[str, int]:
        key = norm(app.removesuffix(".exe"))
        note = " ".join(scrub(note).split())[:MAX_NOTE_CHARS]
        if not key or not note:
            raise ValueError("give the program name and a short note")
        with self._lock:
            data = self.app_notes()
            notes = [n for n in data.get(key, []) if n.lower() != note.lower()]
            notes.append(note)
            data[key] = notes[-MAX_NOTES_PER_APP:]
            _atomic_write(self.notes_path, json.dumps(data, indent=2, ensure_ascii=False))
        return key, len(data[key])

    def delete_app_notes(self, app: str) -> bool:
        key = norm(app.removesuffix(".exe"))
        with self._lock:
            data = self.app_notes()
            if key not in data:
                return False
            del data[key]
            _atomic_write(self.notes_path, json.dumps(data, indent=2, ensure_ascii=False))
            return True

    def app_note_count(self) -> int:
        return sum(len(v) for v in self.app_notes().values())

    # ---- the request in progress ---------------------------------------------------------------------
    def checkpoint(self, data: dict[str, Any]) -> None:
        try:
            _atomic_write(self.running_path, scrub(json.dumps(data, ensure_ascii=False)))
        except OSError as e:
            log.warning("could not write the checkpoint: %s", e)

    def clear_checkpoint(self) -> None:
        self.running_path.unlink(missing_ok=True)

    def adopt_interrupted(self) -> dict[str, Any] | None:
        """At startup: a checkpoint left by a run that never finished becomes the 'interrupted' request the UI
        offers to resume. It moves to its own file first, so this run's own checkpoints cannot overwrite it."""
        if self.running_path.exists():
            try:
                os.replace(self.running_path, self.interrupted_path)
            except OSError:
                pass
        return self.interrupted()

    def interrupted(self) -> dict[str, Any] | None:
        try:
            data = json.loads(self.interrupted_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return None
        return data if isinstance(data, dict) and data.get("text") else None

    def clear_interrupted(self) -> None:
        self.interrupted_path.unlink(missing_ok=True)

    # ---- saved tools ---------------------------------------------------------------------------------
    def save_tool(self, name: str, description: str, parameters: dict[str, Any], code: str) -> None:
        self.tools_dir.mkdir(parents=True, exist_ok=True)
        if not (self.tools_dir / f"{name}.json").exists() and len(self.saved_tools()) >= MAX_TOOLS:
            raise ValueError("too many saved tools; delete one first")
        _atomic_write(self.tools_dir / f"{name}.json",
                      scrub(json.dumps({"name": name, "description": description, "parameters": parameters,
                                        "code": code, "created": now_ms()}, indent=2, ensure_ascii=False)))

    def saved_tools(self) -> list[dict[str, Any]]:
        out = []
        for p in sorted(self.tools_dir.glob("*.json")) if self.tools_dir.is_dir() else []:
            try:
                d = json.loads(p.read_text(encoding="utf-8"))
            except (OSError, ValueError):
                continue
            if all(k in d for k in ("name", "description", "parameters", "code")):
                out.append(d)
        return out

    def delete_tool(self, name: str) -> bool:
        if not re.fullmatch(r"[a-z][a-z0-9_]{2,40}", name):
            return False
        p = self.tools_dir / f"{name}.json"
        existed = p.exists()
        p.unlink(missing_ok=True)
        return existed

    # ---- reset ---------------------------------------------------------------------------------------
    def counts(self) -> dict[str, int]:
        return {"history": self.history_count(), "app_notes": self.app_note_count(),
                "routines": len(self.routines()), "tools": len(self.saved_tools())}

    def reset(self) -> dict[str, int]:
        """Deletes the history and the per-app notes. Routines and saved tools stay. Returns what was deleted."""
        with self._lock:
            gone = {"history": self.history_count(), "app_notes": self.app_note_count()}
            self.clear_history()
            self.notes_path.unlink(missing_ok=True)
        return gone
