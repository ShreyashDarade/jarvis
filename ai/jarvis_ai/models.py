"""Model factory: asks each provider which models the key can use, live, and offers only what comes back.

There is no built-in model menu. The preference lists below only pick a default from what the provider
returned; if none of them is offered, the first returned model that fits the role is used.
"""
from __future__ import annotations

import asyncio
import re
import time
from dataclasses import dataclass, field
from typing import Any

import httpx

from . import logsetup

log = logsetup.get("models")

OPENAI_URL = "https://api.openai.com/v1/models"
ANTHROPIC_URL = "https://api.anthropic.com/v1/models?limit=1000"
GEMINI_URL = "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000"
CACHE_SECONDS = 600

# Defaults are picked in this order from the live list (never offered if the provider did not return them).
VOICE_PREF = ("gpt-realtime-2.1", "gpt-realtime-2", "gpt-realtime")
BACKEND_PREF = ("gpt-5.5", "gpt-5.4", "gpt-5.2", "gpt-5.1", "gpt-4.1", "gpt-4o")
CODE_PREF = ("gpt-6.1-sol", "gpt-6.2-sol", "gpt-6-sol", "gpt-5.5", "gpt-5.4")
# The checker is the cheapest model that can also read a picture: the nano tier of the newest generation the key
# lists, then the mini tier. The provider's list says nothing about price or vision, so these are name preferences
# applied to what the provider actually returned.
CHECKER_PREF = ("gpt-5.4-nano", "gpt-5-nano", "gpt-4.1-nano", "gpt-5.4-mini", "gpt-5-mini", "gpt-4.1-mini", "gpt-4o-mini")
TRANSCRIBE_PREF = ("gpt-4o-mini-transcribe", "gpt-4o-transcribe", "gpt-transcribe", "whisper-1")

_NOT_CHAT = ("audio", "realtime", "tts", "transcribe", "search", "image", "embedding", "moderation", "instruct", "live",
             "whisper", "dall-e", "translate", "codex", "computer-use", "deep-research", "cyber", "healthcare", "pro")
_NOT_VOICE = ("transcribe", "translate", "whisper")


def _is_release_of(model_id: str, pref: str) -> bool:
    """The preferred model itself, or a dated/tagged release of it; never a variant that only shares the prefix."""
    if not model_id.startswith(pref):
        return False
    rest = model_id[len(pref):]
    return rest == "" or rest == "-latest" or bool(re.match(r"-\d", rest))


def pick(ids: list[str], prefs: tuple[str, ...]) -> str:
    for pref in prefs:
        hits = sorted((i for i in ids if _is_release_of(i, pref)), key=len)  # the undated alias tracks the current release
        if hits:
            return hits[0]
    return ""


def _version_key(model_id: str) -> tuple:
    return tuple(int(n) for n in re.findall(r"\d+", model_id))


def is_voice(model_id: str) -> bool:
    low = model_id.lower()
    return (low.startswith("gpt-realtime") or low.startswith("gpt-live")) and not any(b in low for b in _NOT_VOICE)


def is_chat(model_id: str) -> bool:
    low = model_id.lower()
    ok = low.startswith(("gpt-", "chatgpt-")) or bool(re.match(r"o\d", low))
    return ok and not any(b in low for b in _NOT_CHAT)


def transport_kind(model_id: str) -> str:
    """gpt-live-* speaks the live-session protocol; gpt-realtime-* speaks the Realtime API."""
    return "live" if model_id.lower().startswith("gpt-live") else "realtime"


def pick_voice(voice_ids: list[str]) -> str:
    if (hit := pick(voice_ids, VOICE_PREF)):
        return hit
    lives = sorted((i for i in voice_ids if i.lower().startswith("gpt-live")), key=lambda i: (_version_key(i), -len(i)), reverse=True)
    return lives[0] if lives else (sorted(voice_ids)[0] if voice_ids else "")


@dataclass
class Catalog:
    providers: dict[str, dict[str, Any]] = field(default_factory=dict)   # name -> {ok, count, error}
    voice: list[str] = field(default_factory=list)
    chat: list[str] = field(default_factory=list)          # OpenAI chat models the agents can use
    transcribe: list[str] = field(default_factory=list)
    others: dict[str, list[str]] = field(default_factory=dict)   # anthropic / gemini ids, listed live
    fetched_at: float = 0.0

    def public(self) -> dict[str, Any]:
        return {"providers": self.providers, "voice": self.voice, "chat": self.chat, "others": self.others}


class ModelCatalog:
    def __init__(self, openai_key: str, anthropic_key: str = "", gemini_key: str = "", client: httpx.AsyncClient | None = None):
        self._keys = {"openai": openai_key, "anthropic": anthropic_key, "gemini": gemini_key}
        self._http = client or httpx.AsyncClient(timeout=20.0)
        self._cache = Catalog()
        self._lock = asyncio.Lock()

    def key_presence(self) -> dict[str, bool]:
        return {name: bool(key) for name, key in self._keys.items()}

    async def get(self, force: bool = False) -> Catalog:
        async with self._lock:
            if force or not self._cache.fetched_at or time.monotonic() - self._cache.fetched_at > CACHE_SECONDS:
                self._cache = await self._discover()
            return self._cache

    async def _discover(self) -> Catalog:
        started = time.monotonic()
        results = await asyncio.gather(self._openai(), self._anthropic(), self._gemini())
        cat = Catalog(fetched_at=time.monotonic())
        for name, (ids, error) in zip(("openai", "anthropic", "gemini"), results):
            if not self._keys[name]:
                cat.providers[name] = {"ok": False, "count": 0, "error": "no key set"}
            elif error:
                cat.providers[name] = {"ok": False, "count": 0, "error": error}
            else:
                cat.providers[name] = {"ok": True, "count": len(ids), "error": ""}
        oa = results[0][0]
        cat.voice = sorted((i for i in oa if is_voice(i)), key=lambda i: (len(i), i))
        cat.chat = sorted((i for i in oa if is_chat(i)), key=lambda i: (_version_key(i), -len(i)), reverse=True)
        cat.transcribe = [i for i in oa if "transcribe" in i.lower()]
        for name, idx in (("anthropic", 1), ("gemini", 2)):
            if results[idx][0]:
                cat.others[name] = results[idx][0]
        log.info("model discovery in %.0f ms: %s; voice=%s", (time.monotonic() - started) * 1000,
                 {k: (v["count"] if v["ok"] else v["error"]) for k, v in cat.providers.items()}, cat.voice)
        return cat

    async def _fetch(self, name: str, url: str, headers: dict[str, str], extract) -> tuple[list[str], str]:
        if not self._keys[name]:
            return [], "no key set"
        try:
            r = await self._http.get(url, headers=headers)
            if r.status_code >= 400:
                return [], f"HTTP {r.status_code}"
            return extract(r.json()), ""
        except Exception as e:  # network down, bad JSON: report it, keep the app running
            log.warning("%s model list failed: %s", name, type(e).__name__)
            return [], type(e).__name__

    async def _openai(self):
        return await self._fetch("openai", OPENAI_URL, {"Authorization": f"Bearer {self._keys['openai']}"},
                                 lambda d: [m["id"] for m in d.get("data", []) if m.get("id")])

    async def _anthropic(self):
        return await self._fetch("anthropic", ANTHROPIC_URL,
                                 {"x-api-key": self._keys["anthropic"], "anthropic-version": "2023-06-01"},
                                 lambda d: [m["id"] for m in d.get("data", []) if m.get("id")])

    async def _gemini(self):
        def extract(d):
            return [m["name"].removeprefix("models/") for m in d.get("models", [])
                    if "generateContent" in m.get("supportedGenerationMethods", [])]
        return await self._fetch("gemini", GEMINI_URL, {"x-goog-api-key": self._keys["gemini"]}, extract)


def pick_checker(chat_ids: list[str]) -> str:
    """The cheapest vision-capable chat model on the list: a preferred nano/mini release, else any 'nano', else any
    'mini', else nothing (the caller falls back to the agent model)."""
    if (hit := pick(chat_ids, CHECKER_PREF)):
        return hit
    for tier in ("nano", "mini"):
        tiers = sorted((i for i in chat_ids if tier in i.lower()), key=lambda i: (_version_key(i), -len(i)), reverse=True)
        if tiers:
            return tiers[0]
    return ""


@dataclass(frozen=True)
class Choice:
    voice: str
    backend: str
    code: str
    transcribe: str
    problems: tuple[str, ...] = ()
    checker: str = ""


def resolve(cat: Catalog, saved: dict[str, str], env: dict[str, str]) -> Choice:
    """The user's saved choice if the provider still offers it, else an env override, else the preferred default."""
    problems: list[str] = []

    def one(role: str, offered: list[str], default: str) -> str:
        for source, value in (("saved", saved.get(role, "")), ("env", env.get(role, ""))):
            if value and (value in offered or not offered):   # an empty list means discovery failed: trust the value
                return value
            if value:
                problems.append(f"{role} model '{value}' ({source}) is not offered by the provider; using the default")
        return default if default in offered or not offered else ""

    voice = one("voice", cat.voice, pick_voice(cat.voice))
    backend = one("backend", cat.chat, pick(cat.chat, BACKEND_PREF) or (cat.chat[0] if cat.chat else ""))
    code = one("code", cat.chat, pick(cat.chat, CODE_PREF) or backend)
    checker = one("checker", cat.chat, pick_checker(cat.chat) or backend)
    transcribe = pick(cat.transcribe, TRANSCRIBE_PREF) or (cat.transcribe[0] if cat.transcribe else "")
    return Choice(voice, backend, code, transcribe, tuple(problems), checker)
