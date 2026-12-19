import os
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent  # the repo root

OFF_VALUES = {"0", "false", "no", "off"}


def load_dotenv(path: Path) -> None:
    """Reads KEY=VALUE lines from a .env file into the environment without overriding anything already set.
    The values are never printed or logged."""
    try:
        text = path.read_text(encoding="utf-8")
    except OSError:
        return
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, _, value = line.partition("=")
        key, value = key.strip().removeprefix("export ").strip(), value.strip()
        if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
            value = value[1:-1]
        if key and key not in os.environ:
            os.environ[key] = value


def default_state_dir() -> Path:
    base = os.environ.get("LOCALAPPDATA")
    return Path(base) / "Jarvis" / "web" if base else ROOT / ".jarvis-state"


@dataclass(frozen=True)
class Settings:
    api_key: str                # OpenAI: voice, agents
    anthropic_key: str          # used only to list models live
    gemini_key: str             # used only to list models live
    port: int
    secret: str
    backend_model: str          # optional override; empty means "pick from the live model list"
    code_model: str             # optional override; empty means "pick from the live model list"
    voice_model: str            # optional override; empty means "pick from the live model list"
    checker_model: str          # optional override for the small checker model
    voice: str
    workspace: Path
    audit_log: Path
    log_file: Path
    state_dir: Path
    sandbox_image: str
    windows_ui_control: bool

    @classmethod
    def from_env(cls) -> "Settings":
        load_dotenv(ROOT / ".env")
        env = os.environ
        return cls(
            api_key=env.get("OPENAI_API_KEY", ""),
            anthropic_key=env.get("ANTHROPIC_API_KEY", ""),
            gemini_key=env.get("GEMINI_API_KEY", "") or env.get("GOOGLE_API_KEY", ""),
            port=int(env.get("JARVIS_AI_PORT", "8766")),
            secret=env.get("JARVIS_AI_SECRET", ""),
            backend_model=env.get("JARVIS_BACKEND_MODEL", ""),
            code_model=env.get("JARVIS_CODE_MODEL", ""),
            voice_model=env.get("JARVIS_VOICE_MODEL", ""),
            checker_model=env.get("JARVIS_CHECKER_MODEL", ""),
            voice=env.get("JARVIS_VOICE", "marin"),
            workspace=Path(env.get("JARVIS_WORKSPACE", ROOT / "workspace")),
            audit_log=Path(env.get("JARVIS_AUDIT_LOG", ROOT / "jarvis_audit.log")),
            log_file=Path(env.get("JARVIS_AI_LOG", ROOT / "jarvis_ai.log")),
            state_dir=Path(env.get("JARVIS_STATE_DIR") or default_state_dir()),
            sandbox_image=env.get("JARVIS_SANDBOX_IMAGE", "python:3.12-slim"),
            # On by default. What it may do is decided once at setup (the policy); turn the tools off
            # entirely with JARVIS_WINDOWS_UI_CONTROL=0 (or start.ps1 -NoWindowsUi).
            windows_ui_control=env.get("JARVIS_WINDOWS_UI_CONTROL", "1").strip().lower() not in OFF_VALUES,
        )
