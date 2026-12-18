"""Protected paths. Writing, moving or deleting inside the Windows system folders, program folders, drive roots,
Jarvis's own code and state, and reading credential stores, is refused whatever the setup policy says."""
from __future__ import annotations

import os
from pathlib import Path

from ..config import ROOT, default_state_dir

# Credential and secret locations: never read or written.
_SECRET_NAMES = {".env", ".ssh", ".aws", ".gnupg", ".azure", ".kube", ".docker", ".npmrc", ".pypirc", ".netrc",
                 "id_rsa", "id_ed25519", "id_ecdsa", "credentials", "secrets.json", "login data", "cookies",
                 "web data", "local state", "key4.db", "logins.json"}
_SECRET_FRAGMENTS = ("\\microsoft\\credentials", "\\microsoft\\protect", "\\microsoft\\vault",
                     "\\google\\chrome\\user data", "\\microsoft\\edge\\user data", "\\bravesoftware\\",
                     "\\mozilla\\firefox\\profiles", "\\opera software\\", "\\1password", "\\bitwarden", "\\keepass")


def _norm(p: Path | str) -> str:
    return str(p).lower().rstrip("\\/")


def _system_roots() -> list[str]:
    env = os.environ
    names = ["SystemRoot", "windir", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"]
    roots = {_norm(env[n]) for n in names if env.get(n)}
    return sorted(roots | {_norm(r"C:\Windows"), _norm(r"C:\Program Files"), _norm(r"C:\Program Files (x86)"),
                           _norm(r"C:\ProgramData")})


def _own_roots() -> list[str]:
    return [_norm(ROOT / d) for d in ("ai", "backend", "frontend", "desktop", ".git")] + \
           [_norm(ROOT / ".env"), _norm(default_state_dir()), _norm(os.environ.get("JARVIS_STATE_DIR", "") or default_state_dir())]


def _inside(path: str, root: str) -> bool:
    return bool(root) and (path == root or path.startswith(root + "\\"))


def is_secret(path: Path) -> bool:
    n = _norm(path)
    parts = {part.lower() for part in path.parts}
    return bool(parts & _SECRET_NAMES) or any(f in n + "\\" for f in _SECRET_FRAGMENTS)


def refusal(path: Path, write: bool) -> str | None:
    """Why Jarvis must not touch `path` this way, or None. `write` covers write, move, delete and overwrite."""
    n = _norm(path)
    if is_secret(path):
        return f"{path.name or path} is a credential or secret location and is always off limits"
    if not write:
        return None
    if len(path.parts) <= 2:    # C:\ itself, or anything placed directly in a drive root
        return "drive roots are protected from changes"
    if any(_inside(n, r) for r in _system_roots()):
        return "Windows and program folders are protected from changes"
    if any(_inside(n, r) for r in _own_roots()):
        return "Jarvis's own code and settings are protected from changes"
    if n.endswith("\\$recycle.bin") or "\\$recycle.bin\\" in n or "\\system volume information" in n:
        return "system folders are protected from changes"
    return None


def resolve(raw: str) -> Path:
    return Path(os.path.expandvars(os.path.expanduser(str(raw).strip()))).resolve()
