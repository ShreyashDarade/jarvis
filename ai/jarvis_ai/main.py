"""Composition root: the only place concrete classes are wired together."""
import asyncio
import atexit
import json
import os
import sys

from . import logsetup
from .adapters.audit_file import FileAuditLog
from .adapters.openai_live import LiveSettings, OpenAILiveTransport, OpenAIRealtimeTransport
from .adapters.openai_responses import OpenAIResponsesClient
from .adapters.ws_server import AIServer, WebSocketSink
from .agents.catalog import AgentCatalog, AgentSpec
from .agents.runner import AgentRunner
from .application.checker import Checker
from .application.control import Controller
from .application.hub import EventHub
from .application.session import AssistantSession
from .application.tasks import TaskManager, Toolbox
from .application.tool_executor import ToolExecutor
from .application.turns import TurnRecorder
from .config import Settings
from .memory.store import MemoryStore
from .models import Choice, ModelCatalog, transport_kind
from .policy.store import SetupStore
from .prompts import (ANALYST_INSTRUCTIONS, CODER_INSTRUCTIONS, Capabilities, backend_instructions, live_instructions,
                      typed_request_instructions)
from .sandbox.docker_sandbox import DockerSandbox
from .tools.apps import FindApps, OpenApp, StartMenuIndex
from .tools.code import CreateTool, RunCode, load_saved_tools
from .tools.notes import SaveAppNote
from .tools.ocr import OcrScreen
from .tools.delegate import DelegateTask
from .tools.file_ops import FileOps
from .tools.files import ListFiles, ReadFile, WriteFile
from .tools.launchers import OpenUrl
from .tools.registry import ToolRegistry
from .tools.shell import RunShellCommand
from .tools.system import Clipboard, ListProcesses, SystemInfo, Volume
from .tools.system_files import ReadSystemFile, WriteSystemFile
from .tools.windows_manage import ListWindows, ManageWindow
from .tools.workspace import Workspace
from .tools.windows_ui import ClickInWindow, FocusWindow, InspectActiveWindow, PressKeyInWindow, ReadScreen, TypeInWindow, Win32Desktop

# What the voice model may call directly. Code execution is reachable only through the coder agent.
BASE_LIVE_TOOLS = ("open_app", "find_apps", "open_url", "list_files", "read_file", "write_file",
                   "read_system_file", "write_system_file", "file_ops", "run_shell_command", "system_info",
                   "list_processes", "clipboard", "volume", "delegate_task", "save_app_note")
WINDOW_LIVE_TOOLS = ("inspect_active_window", "focus_window", "list_windows", "manage_window", "read_screen", "ocr_screen",
                     "click_in_window", "type_in_window", "press_key_in_window")
AGENT_FILE_TOOLS = ("list_files", "read_file", "write_file", "read_system_file", "write_system_file")


def main() -> None:
    settings = Settings.from_env()
    log = logsetup.setup_logging(settings.log_file)
    log.info("AI service starting (windows_ui_control=%s)", settings.windows_ui_control)
    if not settings.api_key:
        sys.exit("OPENAI_API_KEY is not set in the environment or the repo-root .env")
    if not settings.secret:
        sys.exit("JARVIS_AI_SECRET is not set (the Go gateway provides it)")

    audit = FileAuditLog(settings.audit_log)
    store = SetupStore(settings.state_dir)
    log.info("settings file: %s (setup done: %s)", store.path, store.is_setup)
    memory = MemoryStore(store.directory)
    interrupted = memory.adopt_interrupted()
    if interrupted:
        log.info("an unfinished request from the last run can be resumed (%d steps done)", len(interrupted.get("steps") or []))
    hub = EventHub()
    workspace = Workspace(settings.workspace)
    sandbox = DockerSandbox(settings.sandbox_image, workspace=workspace.root)
    if sandbox.available():
        log.info("sandbox: Docker ready (%s)", settings.sandbox_image)
        print(f"Sandbox: Docker ready ({settings.sandbox_image})", flush=True)
    else:
        log.info("sandbox: Docker not available, code execution disabled")
        print("Sandbox: Docker not available - code execution is DISABLED (it will not run unisolated)", flush=True)

    models = OpenAIResponsesClient(settings.api_key)
    catalog = ModelCatalog(settings.api_key, settings.anthropic_key, settings.gemini_key)

    # Each browser session gets its own registry so dynamic tools never leak between sessions.
    apps = StartMenuIndex()  # shared: the app list is cached for a few minutes
    desktop = None
    if settings.windows_ui_control:
        try:
            desktop = Win32Desktop()
            log.info("windows UI control: on")
            print("Windows UI control: ON (desktop apps, windows, OCR screen reading and input)", flush=True)
        except RuntimeError as e:
            log.warning("windows UI control unavailable: %s", e)
            print(f"Windows UI control: unavailable ({e})", flush=True)
    else:
        print("Windows UI control: off", flush=True)
    live_tools = BASE_LIVE_TOOLS + (WINDOW_LIVE_TOOLS if desktop else ())

    def make_registry() -> ToolRegistry:
        reg = ToolRegistry([
            OpenApp(apps, desktop=desktop), FindApps(apps), OpenUrl(), SystemInfo(), ListProcesses(), Clipboard(), Volume(),
            ListFiles(workspace), ReadFile(workspace), WriteFile(workspace),
            ReadSystemFile(), WriteSystemFile(), FileOps(), RunShellCommand(), RunCode(sandbox), SaveAppNote(memory),
        ])
        if desktop:
            for tool in (InspectActiveWindow(desktop), FocusWindow(desktop), ListWindows(desktop), ManageWindow(desktop),
                         ReadScreen(desktop), OcrScreen(desktop), ClickInWindow(desktop), TypeInWindow(desktop),
                         PressKeyInWindow(desktop)):
                reg.register(tool)
        reg.register(CreateTool(reg, sandbox, memory))
        saved = load_saved_tools(reg, sandbox, memory)   # tools the model saved in earlier sessions
        if saved:
            log.info("saved tools loaded: %s", saved)
        return reg

    checker = Checker(models, lambda: _checker_model(), lambda: store.option("risk_check"))

    async def _checker_model() -> str:
        return (await controller.choice()).checker

    def new_toolbox(choice: Choice):
        """A fresh registry, executor and agent runner. Dynamic tools never leak between sessions or requests."""
        policy = store.policy   # fixed while it is used: it only changes through Run setup again
        caps = Capabilities(windows_ui=bool(desktop), code=sandbox.available(), **policy.as_dict())
        agents = AgentCatalog(
            [
                AgentSpec("coder", CODER_INSTRUCTIONS, choice.code,
                          ("run_code", "create_tool", "file_ops") + AGENT_FILE_TOOLS, include_dynamic=True),
                AgentSpec("analyst", ANALYST_INSTRUCTIONS, choice.backend, ("list_files", "read_file", "read_system_file")),
            ],
            adhoc_model=choice.backend,
            adhoc_tools=("list_files", "read_file", "read_system_file"),
        )
        reg = make_registry()
        executor = ToolExecutor(reg, store, audit, memory, checker)
        runner = AgentRunner(models, executor, reg, audit)
        reg.register(DelegateTask(agents, runner))
        return reg, executor, runner, caps

    async def make_toolbox() -> Toolbox:
        choice = await controller.choice()
        if not choice.backend:
            raise RuntimeError("the provider returned no usable agent model; check OPENAI_API_KEY and press Refresh models")
        _, executor, runner, caps = new_toolbox(choice)
        spec = AgentSpec("task", typed_request_instructions(caps), choice.backend, live_tools, include_dynamic=True)
        return Toolbox(executor, runner, spec)

    def build(sink: WebSocketSink, choice: Choice) -> AssistantSession:
        reg, executor, _, caps = new_toolbox(choice)
        kind = transport_kind(choice.voice)
        log.info("building session: voice=%s (%s) backend=%s code=%s checker=%s transcribe=%s policy=%s options=%s",
                 choice.voice, kind, choice.backend, choice.code, choice.checker or "-", choice.transcribe or "-",
                 store.policy.as_dict(), store.options())
        schemas = lambda: reg.schemas(live_tools, include_dynamic=True)   # noqa: E731 (also what the model sees mid-session)
        live = LiveSettings(
            settings.api_key, choice.voice, choice.backend, settings.voice, schemas(),
            live_instructions(caps), backend_instructions(caps), choice.transcribe,
            direct_instructions=live_instructions(caps, direct=True),
        )
        transport = OpenAILiveTransport(live) if kind == "live" else OpenAIRealtimeTransport(live)
        return AssistantSession(transport, executor, sink, audit, tasks, schemas)

    facts = {"sandbox": {"available": sandbox.available(), "image": settings.sandbox_image},
             "windows_ui": bool(desktop)}
    controller = Controller(store, catalog, {"voice": settings.voice_model, "backend": settings.backend_model,
                                             "code": settings.code_model, "checker": settings.checker_model}, facts, memory)

    async def push_state() -> None:
        await hub.emit(await controller.state())

    recorder = TurnRecorder(memory, lambda: store.option("keep_history"))
    tasks = TaskManager(store, memory, hub, recorder, make_toolbox, desktop, push_state)
    controller.tasks = tasks
    server = AIServer("127.0.0.1", settings.port, settings.secret, controller, build, audit, tasks, hub, memory)

    # The MCP stdio server (python -m jarvis_ai.mcp) finds this running service through this file.
    runtime = store.directory / "runtime.json"
    store.directory.mkdir(parents=True, exist_ok=True)
    runtime.write_text(json.dumps({"port": settings.port, "secret": settings.secret, "pid": os.getpid()}), encoding="utf-8")
    atexit.register(lambda: runtime.unlink(missing_ok=True))
    asyncio.run(server.serve_forever())


if __name__ == "__main__":
    main()
