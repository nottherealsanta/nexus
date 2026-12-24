"""Single-file configuration primitives (PLAN.md A1).

Adapted from old Nexus nexus/config/layers.py and schema.py: nexus10 uses one
file and keeps invalid keys isolated rather than rejecting the entire config.
The daemon exposes this inventory through its configuration API.
"""
from __future__ import annotations

import copy
import hashlib
import json
import logging
import os
import re
import secrets
import threading
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

import tomlkit
from tomlkit.exceptions import ParseError

from . import browser_engines
from .paths import home
from .voice.store import default_stt_model

CASCADE_URL_DEFAULT = "http://100.96.162.55:8081/v1"
CASCADE_MODEL_DEFAULT = "/Users/santa/repos/voice-cascade-bench/minicpm5-mlx"
CASCADE_BACKEND_DEFAULT = "mlx"
CASCADE_REASONING_EFFORT_DEFAULT = ""
CASCADE_EXTRA_BODY_DEFAULT = {
    "enable_thinking": False,
    "temperature": 0.7,
    "top_p": 0.8,
    "top_k": 20,
    "presence_penalty": 1.5,
}

log = logging.getLogger(__name__)


def _machine_memory_bytes() -> int:
    try:
        value = int(os.sysconf("SC_PHYS_PAGES")) * int(os.sysconf("SC_PAGE_SIZE"))
        if value > 0:
            return value
    except (AttributeError, OSError, ValueError):
        pass
    return 8 * 1024 * 1024 * 1024


# Only settings whose semantics are already defined here are exposed. Later
# increments can extend this inventory without changing the file format.
DEFAULTS: dict[str, dict[str, Any]] = {
    "defaults": {"effort": "", "agent": "", "permission": "allow"},
    "agents": {"models": {}, "fallbacks": {}, "efforts": {}},
    "workers": {"claude_backend": "sdk", "antigravity": False},
    # `[zmx]` is the pre-rename spelling. It stays readable and writable as an alias for older clients and files.
    "zmx": {"claude_backend": "sdk", "antigravity": False},
    "tools": {"disabled": [], "permission": {}, "shared_rust_builds": True},
    "context": {"handoff_percent": 80, "child_handoff_tokens": 350000, "child_handoff_percent": 60,
                "handoff_tail_turns": 3, "handoff_tail_tokens": 20000,
                "title_models": ["copilot/gpt-6-luna", "codex/gpt-6-luna"]},
    "sessions": {"auto_archive_idle_seconds": 3600, "keep_cache_warm": True},
    "automations": {"enabled": True, "check_model": ""},
    "usage": {"refresh_minutes": 10},
    "ui": {"detail": "medium", "time_format": "24h", "reduced_motion": False, "favorite_models": [], "onboarded": False},
    "links": {"open_in": "nexus"},
    "web": {"search_url": "http://127.0.0.1:18765/search", "fetch_timeout_s": 15},
    "browser": {"engine": browser_engines.DEFAULT, "always_allow_user": False, "show_window": False, "user_browser": "Google Chrome", "user_browser_path": "", "user_browser_profile": ""},
    "mcp": {"full_definitions": False, "max_listed_tools": 25},
    "lsp": {"enabled": False, "idle_minutes": 10, "max_servers": 6,
            "max_memory_mb": max(1, int(_machine_memory_bytes() // (4 * 1024 * 1024)))},
    "pwa": {"enabled": False},
    "voice": {"stt_model": default_stt_model()},
    "speech": {"tts_model": "gradium/phonon-40m-en", "voice": "default"},
    "wake": {"acknowledgements": ["Yes?", "Mm-hm?", "I'm here.", "Go ahead."]},
    "manager": {"enabled": False, "mode": "duplex", "duplex_url": "ws://127.0.0.1:8765/voice",
                "cascade_url": CASCADE_URL_DEFAULT, "cascade_model": CASCADE_MODEL_DEFAULT,
                "cascade_backend": CASCADE_BACKEND_DEFAULT,
                "cascade_reasoning_effort": CASCADE_REASONING_EFFORT_DEFAULT,
                "cascade_extra_body": dict(CASCADE_EXTRA_BODY_DEFAULT),
                "cascade_context_tokens": 16384,
                "live_warm": False, "record_calls": False, "model": "copilot/gpt-6-luna", "effort": "medium", "idle_episode_minutes": 30,
                "max_episode_tokens": 24000, "proactive": "attention", "proactive_interval_seconds": 20, "approvals": "spoken", "talk": "tap"},
}


SCHEMA: dict[str, dict[str, Any]] = {
    "workers.claude_backend": {"type": "string", "enum": ["sdk", "cli"],
                               "description": "Legacy setting; Claude Code PTY workers are unavailable"},
    "workers.antigravity": {"type": "boolean", "description": "Run Antigravity subagents on the CLI over ACP; CLI permissions apply, not Nexus rules"},
    "zmx.claude_backend": {"type": "string", "enum": ["sdk", "zmx"],
                           "description": "Legacy alias for workers.claude_backend; PTY workers are unavailable"},
    "zmx.antigravity": {"type": "boolean", "description": "Alias for workers.antigravity"},
    "ui.detail": {"type": "string", "enum": ["low", "medium", "high"]},
    "ui.time_format": {"type": "string", "enum": ["24h", "12h", "system"],
                       "description": "how clients show clock times: 24h (default), 12h, or follow the system"},
    "ui.reduced_motion": {"type": "boolean"},
    "links.open_in": {"type": "string", "enum": ["nexus", "system"],
                      "description": "where timeline links open by default"},
    "ui.onboarded": {"type": "boolean", "description": "the first-run onboarding was finished or skipped; both clients open it until this is true"},
    "ui.favorite_models": {"type": "array", "items": {"type": "string"},
                           "description": "provider/model refs the model picker lists first, even while filtering"},
    "usage.refresh_minutes": {"type": "integer", "minimum": 1, "maximum": 1440,
                              "description": "minutes between provider usage refreshes"},
    "agents.models": {"type": "object", "description": "per-child-agent model refs; a new subagent picks one with equal probability"},
    "agents.fallbacks": {"type": "object", "description": "per-child-agent ordered fallback model refs"},
    "agents.efforts": {"type": "object", "description": "per-child-agent, per-model reasoning effort: {agent: {provider/model: effort}}; a subagent running that model uses it"},
    "defaults.effort": {"type": "string"},
    "defaults.agent": {"type": "string"},
    "defaults.permission": {"type": "string", "enum": ["allow", "ask"]},
    "tools.disabled": {"type": "array", "items": {"type": "string"}},
    "tools.shared_rust_builds": {"type": "boolean", "description": "Rust builds in every worktree of a repository share one intermediate build folder under ~/.cargo/build (CARGO_BUILD_BUILD_DIR); skipped when you set your own build or target dir"},
    "tools.permission": {"type": "object", "description": "rule = allow | ask | deny, e.g. \"bash(git push*)\" = \"deny\"; "
                         "deny always wins, otherwise the last matching rule decides"},
    "context.handoff_percent": {"type": "integer", "minimum": 0, "maximum": 100,
                                "description": "after a turn that leaves a root session at least this full, continue in a new session "
                                "from a handoff summary; 0 turns the automatic handoff off"},
    "context.child_handoff_tokens": {"type": "integer", "minimum": 0,
                                     "description": "after a turn that leaves a named child with at least this many input tokens, "
                                     "continue it in a new child session from a handoff summary; 0 turns this limit off"},
    "context.child_handoff_percent": {"type": "integer", "minimum": 0, "maximum": 100,
                                      "description": "after a turn that leaves a named child at least this full, continue it in a "
                                      "new child session from a handoff summary; 0 turns this limit off"},
    "context.handoff_tail_turns": {"type": "integer", "minimum": 0,
                                   "description": "up to this many recent turns of the old session follow a handoff summary "
                                   "verbatim in whole units; 0 turns off the carried tail"},
    "context.handoff_tail_tokens": {"type": "integer", "minimum": 0,
                                    "description": "carry no more than this many estimated tokens of the old session's tail "
                                    "after a handoff summary in whole units; 0 turns off the carried tail"},
    "context.title_models": {"type": "array", "items": {"type": "string"},
                             "description": "provider/model refs tried in order to write a session title; if none works the first words "
                             "of the first message stay as the title"},
    "sessions.auto_archive_idle_seconds": {"type": "integer", "minimum": 0, "maximum": 315360000,
                                           "description": "archive a whole root session tree after it has been idle this long; "
                                           "0 turns automatic archiving off"},
    "sessions.keep_cache_warm": {"type": "boolean",
                                 "description": "while a session waits, resend its last Anthropic request with zero output to keep "
                                 "the prompt cache warm; off stops the refreshes"},
    "automations.enabled": {"type": "boolean", "description": "run automations (docs/automations.md); off stops every "
                            "scheduled check without changing the files"},
    "automations.check_model": {"type": "string", "description": "provider/model for plain-words conditions and "
                                "batch: auto when a file names none; empty uses context.title_models in turn"},
    "web.search_url": {"type": "string", "description": "SearXNG /search endpoint for web_search"},
    "web.fetch_timeout_s": {"type": "number", "minimum": 1, "maximum": 60},
    "browser.always_allow_user": {"type": "boolean", "description": "Allow the selected user browser without asking each session"},
    "browser.engine": {"type": "string", "enum": list(browser_engines.CHOICES),
                       "description": "Which browser the agent's Nexus browser uses: auto (CEF, then Chrome for Testing, then a system browser), cef, chrome-for-testing, or system. Read at every browser call"},
    "browser.user_browser": {"type": "string", "description": "Selected Chromium browser"},
    "browser.user_browser_path": {"type": "string", "description": "Custom browser executable path"},
    "browser.user_browser_profile": {"type": "string", "description": "Custom browser user-data directory"},
    "browser.show_window": {"type": "boolean", "description": "off (default): the Nexus browser is launched headed and minimised on a display host "
                            "(headless on a displayless one); on: the window is restored at launch. Read at every browser call"},
    "mcp.full_definitions": {"type": "boolean", "description": "new sessions put every MCP tool's full definition in the context; "
                             "off lists names and descriptions (or only servers past max_listed_tools) and the model uses mcp_tool_search"},
    "mcp.max_listed_tools": {"type": "integer", "minimum": 1, "maximum": 1000,
                             "description": "with full_definitions off: at most this many tools (all servers together) are listed by name"},
    "pwa.enabled": {"type": "boolean",
                    "description": "serve the Rune phone app on loopback and through Tailscale HTTPS; off until you turn it on"},
    "voice.stt_model": {"type": "string", "description": "Hugging Face repo for speech to text, read from the HF cache; selects the Cohere MLX engine or the Parakeet Photon engine"},
    "speech.tts_model": {"type": "string", "description": "Hugging Face repo for text to speech, read from the HF cache"},
    "speech.voice": {"type": "string", "description": "the assistant's voice: default, or an English Phonon voice name such as Easton (nexus/voice/voices.py)"},
    "wake.acknowledgements": {"type": "array", "items": {"type": "string", "maxLength": 40},
                              "description": "short phrases spoken when the wake word is detected, one at random; empty turns the acknowledgement off"},
    "manager.enabled": {"type": "boolean", "description": "the Manager, a voice agent above all sessions (docs/manager.md); off until its soak passes"},
    "manager.mode": {"type": "string", "enum": ["duplex", "live", "cascade"], "description": "which voice front end runs: the WebSocket duplex service, GPT-Live, or Core's cascade voice (local STT/TTS with a remote LLM)"},
    "manager.duplex_url": {"type": "string", "description": "WebSocket URL (ws or wss, no credentials) of the independent full-duplex voice service"},
    "manager.cascade_url": {"type": "string", "description": "OpenAI-compatible HTTP(S) base URL of the remote cascade LLM (no credentials)"},
    "manager.cascade_model": {"type": "string", "description": "model id sent to the cascade LLM server"},
    "manager.cascade_backend": {"type": "string", "enum": ["mlx", "llamacpp"], "description": "cascade LLM server backend: mlx-vlm (default; APC result prefetch) or llama.cpp (Loyal)"},
    "manager.cascade_reasoning_effort": {"type": "string", "enum": ["", "none", "minimal", "low", "medium", "high", "xhigh", "max"], "description": "top-level reasoning_effort sent to the mlx cascade backend; empty string omits it (default)"},
    "manager.cascade_extra_body": {"type": "object", "description": "JSON object merged into every mlx cascade request (replies, result prefetch and compaction summaries)"},
    "manager.cascade_context_tokens": {"type": "integer", "minimum": 1024, "maximum": 262144, "description": "cascade voice context budget in tokens; past 75% the oldest turns are summarised"},
    "manager.live_warm": {"type": "boolean", "description": "prepare a local WebRTC offer while the Manager is enabled in live mode; the provider connects when a call starts"},
    "manager.record_calls": {"type": "boolean", "description": "record GPT-Live calls (input/output wav and events.jsonl, max 30 minutes) under ~/.nexus/manager-recordings; off by default"},
    "manager.model": {"type": "string", "description": "provider/model the Manager always runs on; an unavailable model fails visibly, never falls back"},
    "manager.effort": {"type": "string", "enum": ["low", "medium", "high", "xhigh"], "description": "reasoning effort used for Manager turns"},
    "manager.idle_episode_minutes": {"type": "integer", "minimum": 1, "maximum": 1440, "description": "legacy setting; Manager sessions no longer roll over after idle time"},
    "manager.max_episode_tokens": {"type": "integer", "minimum": 2000, "maximum": 200000, "description": "legacy setting; Manager sessions use compaction instead of token-based rollover"},
    "manager.proactive": {"type": "string", "enum": ["off", "attention", "all"], "description": "retired; the Manager no longer speaks unprompted"},
    "manager.proactive_interval_seconds": {"type": "integer", "minimum": 1, "maximum": 600, "description": "retired; the Manager no longer speaks unprompted"},
    "manager.approvals": {"type": "string", "enum": ["spoken"], "description": "how the Manager answers approvals: a spoken yes is enough (D1)"},
    "manager.talk": {"type": "string", "enum": ["tap"], "description": "tap to talk; hands-free comes later"},
    "mcp.servers": {"type": "object", "masked_fields": ["env", "headers", "credential fields"]},
    "lsp.enabled": {"type": "boolean", "description": "run language servers for code lookups; off until the 0.25 trial (plan 16)"},
    "lsp.idle_minutes": {"type": "integer", "minimum": 1, "maximum": 1440,
                         "description": "stop a language server after this many idle minutes (Rust defaults to 5 when this is unchanged)"},
    "lsp.max_servers": {"type": "integer", "minimum": 1, "maximum": 64,
                        "description": "maximum number of language server processes running at once"},
    "lsp.max_memory_mb": {"type": "integer", "minimum": 1, "maximum": 1000000,
                          "description": "stop the least recently used idle language servers before a start while their total RSS is above this; defaults to a quarter of the machine's memory"},
    "lsp.servers": {"type": "object", "masked_fields": ["env"]},
}


def _valid_duplex_url(value: Any) -> bool:
    if not isinstance(value, str) or not value or len(value) > 2048 or any(c.isspace() for c in value):
        return False
    try:
        parts = urlsplit(value)
        port = parts.port
    except ValueError:
        return False
    if parts.scheme not in ("ws", "wss") or not parts.hostname:
        return False
    if parts.username is not None or parts.password is not None or "@" in parts.netloc or parts.fragment:
        return False
    if not re.fullmatch(r"[A-Za-z0-9._-]+|[0-9A-Fa-f:.]+", parts.hostname):
        return False
    return port is None or 1 <= port <= 65535


def _valid_http_url(value: Any) -> bool:
    if not isinstance(value, str) or not value or len(value) > 2048 or any(c.isspace() for c in value):
        return False
    try:
        parts = urlsplit(value)
        port = parts.port
    except ValueError:
        return False
    if parts.scheme not in ("http", "https") or not parts.hostname:
        return False
    if parts.username is not None or parts.password is not None or "@" in parts.netloc or parts.fragment:
        return False
    if not re.fullmatch(r"[A-Za-z0-9._-]+|[0-9A-Fa-f:.]+", parts.hostname):
        return False
    return port is None or 1 <= port <= 65535


WAKE_ACK_MAX_ITEMS = 10
WAKE_ACK_MAX_CHARS = 40


def normalize_wake_acknowledgements(value: Any) -> list[str] | None:
    """Trim, drop empties, and cap wake acknowledgement phrases; None if the shape is invalid."""
    if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
        return None
    phrases: list[str] = []
    for item in value:
        text = item.strip()
        if not text:
            continue
        phrases.append(text[:WAKE_ACK_MAX_CHARS])
        if len(phrases) >= WAKE_ACK_MAX_ITEMS:
            break
    return phrases


def _valid(section: str, key: str, value: Any) -> bool:
    if section == "wake" and key == "acknowledgements":
        return normalize_wake_acknowledgements(value) is not None
    if section == "manager" and key == "duplex_url":
        return _valid_duplex_url(value)
    if section == "manager" and key == "cascade_url":
        return _valid_http_url(value)
    if section == "links":
        return isinstance(value, str) and value in ("nexus", "system")
    if section in ("workers", "zmx"):
        return isinstance(value, bool) if key == "antigravity" else value in ("sdk", "cli", "zmx")
    if section == "usage":
        return isinstance(value, int) and not isinstance(value, bool) and 1 <= value <= 1440
    if section == "agents" and key == "efforts":
        if not isinstance(value, dict) or len(value) > 200:
            return False
        for name, by_model in value.items():
            if not isinstance(name, str) or not re.fullmatch(r"[a-z0-9_-]+", name):
                return False
            if not isinstance(by_model, dict) or not 1 <= len(by_model) <= 40:
                return False
            for ref, effort in by_model.items():
                if (not isinstance(ref, str) or "/" not in ref or ref != ref.strip() or len(ref) > 200
                        or not isinstance(effort, str) or not re.fullmatch(r"[a-z0-9_-]{1,20}", effort)):
                    return False
        return True
    if section == "agents" and key in ("models", "fallbacks"):
        from .llmhub.hub import split_ref
        if not isinstance(value, dict) or len(value) > 200:
            return False
        for name, refs in value.items():
            if not isinstance(name, str) or not re.fullmatch(r"[a-z0-9_-]+", name):
                return False
            if not isinstance(refs, list) or not 1 <= len(refs) <= 20 or not all(isinstance(ref, str) for ref in refs):
                return False
            if len(set(refs)) != len(refs):
                return False
            try:
                for ref in refs:
                    if "/" not in ref or not split_ref(ref)[1].strip() or ref != ref.strip():
                        return False
            except ValueError:
                return False
        return True
    if section == "ui" and key == "favorite_models":
        return (isinstance(value, list) and len(value) <= 200 and len(set(value)) == len(value)
                and all(isinstance(v, str) and "/" in v and v == v.strip() and len(v) <= 200 for v in value))
    if section == "ui" and key == "time_format":
        return isinstance(value, str) and value in ("24h", "12h", "system")
    if section == "ui":
        return (isinstance(value, bool) if key in ("reduced_motion", "onboarded")
                else isinstance(value, str) and value in ("low", "medium", "high"))
    if section == "context" and key == "title_models":
        from .llmhub.hub import split_ref
        if not isinstance(value, list) or len(value) > 20 or not all(isinstance(v, str) for v in value):
            return False
        try:
            for ref in value:
                split_ref(ref)
        except ValueError:
            return False
        return True
    if section == "context":
        return isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= 100
    if section == "sessions":
        if key == "keep_cache_warm":
            return isinstance(value, bool)
        return (isinstance(value, int) and not isinstance(value, bool)
                and 0 <= value <= 3650 * 86400)
    if section == "automations":
        if key == "enabled":
            return isinstance(value, bool)
        return isinstance(value, str) and len(value) <= 200 and (value == "" or "/" in value)
    if section == "pwa":
        return isinstance(value, bool)
    if section == "web":
        if key == "search_url":
            return isinstance(value, str) and value.startswith(("http://", "https://")) and len(value) <= 2048
        return isinstance(value, (int, float)) and not isinstance(value, bool) and 1 <= value <= 60
    if section == "defaults":
        if not isinstance(value, str):
            return False
        if key == "permission":
            return value in ("allow", "ask")
        return True
    if section == "manager":
        if key in ("enabled", "live_warm", "record_calls"):
            return isinstance(value, bool)
        if key == "cascade_model":
            return isinstance(value, str) and 0 < len(value) <= 200 and value == value.strip()
        if key == "cascade_backend":
            return isinstance(value, str) and value in ("mlx", "llamacpp")
        if key == "cascade_reasoning_effort":
            return isinstance(value, str) and (value == "" or value in ("none", "minimal", "low", "medium", "high", "xhigh", "max"))
        if key == "cascade_extra_body":
            plain = _plain(value)
            return isinstance(plain, dict) and len(plain) <= 100 and all(isinstance(k, str) for k in plain)
        if key == "model":
            from .llmhub.hub import split_ref
            if not isinstance(value, str) or "/" not in value or value != value.strip() or len(value) > 200:
                return False
            try:
                return bool(split_ref(value)[1].strip()) and split_ref(value)[0] not in ("claude-code", "agy")
            except ValueError:
                return False
        if key in ("idle_episode_minutes", "max_episode_tokens", "proactive_interval_seconds"):
            low, high = {"idle_episode_minutes": (1, 1440), "max_episode_tokens": (2000, 200000),
                         "proactive_interval_seconds": (1, 600)}[key]
            return isinstance(value, int) and not isinstance(value, bool) and low <= value <= high
        allowed = {"effort": ("low", "medium", "high", "xhigh"), "mode": ("pipeline", "live", "duplex", "cascade"),
                   "proactive": ("off", "attention", "all"), "approvals": ("spoken",), "talk": ("tap",)}[key]
        return isinstance(value, str) and value in allowed
    if section == "speech" and key == "voice":
        from .voice.voices import valid
        return valid(value)
    if section in ("voice", "speech"):
        return isinstance(value, str) and bool(re.fullmatch(r"[\w.-]+/[\w.-]+", value))
    if section == "browser":
        if key == "engine":
            return isinstance(value, str) and value in browser_engines.CHOICES
        return isinstance(value, str) and len(value) <= 4096 if key in ("user_browser", "user_browser_path", "user_browser_profile") else isinstance(value, bool)
    if section == "mcp":
        if key == "full_definitions":
            return isinstance(value, bool)
        return isinstance(value, int) and not isinstance(value, bool) and 1 <= value <= 1000
    if section == "lsp":
        if key == "enabled":
            return isinstance(value, bool)
        if key == "idle_minutes":
            return isinstance(value, int) and not isinstance(value, bool) and 1 <= value <= 1440
        if key == "max_servers":
            return isinstance(value, int) and not isinstance(value, bool) and 1 <= value <= 64
        if key == "max_memory_mb":
            return isinstance(value, int) and not isinstance(value, bool) and 1 <= value <= 1_000_000
        return False
    if section == "tools" and key == "permission":
        from .permissions import parse_rules
        return isinstance(value, dict) and not parse_rules(_plain(value))[1]
    if section == "tools" and key == "shared_rust_builds":
        return isinstance(value, bool)
    if section == "tools" and key == "disabled":
        if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
            return False
        # A name only some projects define (a project user tool, skill or MCP server) is well formed here;
        # `Runtime.default_disabled` skips names a session's project does not have.
        from .runtime import Runtime
        for name in value:
            try:
                Runtime.check_tool_names([name])
            except ValueError:
                if not re.fullmatch(r"(?:skill:|mcp:)?[A-Za-z0-9][\w.-]{0,63}", name):
                    return False
        return True
    return False


def _plain(value: Any) -> Any:
    if isinstance(value, dict):
        return {str(k): _plain(v) for k, v in value.items()}
    if isinstance(value, list):
        return [_plain(v) for v in value]
    return value.unwrap() if hasattr(value, "unwrap") else value


MASK = "********"


def _mask(value: Any, *, secret: bool = False) -> Any:
    if isinstance(value, dict):
        return {key: _mask(item, secret=secret or key.lower() in {
            "env", "headers", "api_key", "token", "password", "secret", "authorization",
        }) for key, item in value.items()}
    if isinstance(value, list):
        return [_mask(item, secret=secret) for item in value]
    return MASK if secret and isinstance(value, str) else value


def _restore(value: Any, original: Any) -> Any:
    if value == MASK:
        if not isinstance(original, str):
            raise ValueError("masked secret has no existing value")
        return original
    if isinstance(value, dict):
        old = original if isinstance(original, dict) else {}
        return {key: _restore(item, old.get(key)) for key, item in value.items()}
    if isinstance(value, list):
        old = original if isinstance(original, list) else []
        return [_restore(item, old[i] if i < len(old) else None) for i, item in enumerate(value)]
    return value


class ConfigConflict(ValueError):
    """The file no longer matches the revision supplied by the caller."""


class _ConfigEntry:
    """One parsed config file for a path and its on-disk identity."""

    __slots__ = ("computed", "doc", "errors", "key", "lock", "raw")

    def __init__(self, key: tuple[int, int, int, int] | None, raw: bytes, doc: Any, errors: list[str]) -> None:
        self.key = key
        self.raw = raw
        self.doc = doc
        self.errors = errors
        self.computed: tuple[str, dict[str, Any], list[str]] | None = None
        self.lock = threading.Lock()


_CACHE_LOCK = threading.Lock()
_CACHE: dict[str, _ConfigEntry] = {}


def _stat_key(path: Path) -> tuple[int, int, int, int] | None:
    try:
        st = os.stat(path)
    except FileNotFoundError:
        return None
    # ctime catches a rewrite that restored mtime and kept the same size and inode.
    return st.st_mtime_ns, st.st_size, st.st_ino, st.st_ctime_ns


def _parse_config(raw: bytes) -> tuple[Any, list[str]]:
    try:
        return tomlkit.parse(raw.decode("utf-8")), []
    except (UnicodeDecodeError, ParseError):
        return tomlkit.document(), ["config file is not valid UTF-8 TOML"]


class ConfigFile:
    def __init__(self, path: Path | None = None) -> None:
        self.path = path if path is not None else home() / "config.toml"

    def _cache_key(self) -> str:
        return os.path.abspath(os.fspath(self.path))

    def _entry(self) -> _ConfigEntry:
        cache_key = self._cache_key()
        key = _stat_key(self.path)
        with _CACHE_LOCK:
            entry = _CACHE.get(cache_key)
        if entry is not None and entry.key == key:
            return entry
        try:
            with open(self.path, "rb") as handle:
                raw = handle.read()
                st = os.fstat(handle.fileno())
            key = (st.st_mtime_ns, st.st_size, st.st_ino, st.st_ctime_ns)
        except FileNotFoundError:
            raw, key = b"", None
        doc, errors = _parse_config(raw)
        entry = _ConfigEntry(key, raw, doc, errors)
        with _CACHE_LOCK:
            _CACHE[cache_key] = entry
        return entry

    def _invalidate(self) -> None:
        with _CACHE_LOCK:
            _CACHE.pop(self._cache_key(), None)

    def _fresh(self) -> tuple[bytes, Any, list[str]]:
        try:
            raw = self.path.read_bytes()
        except FileNotFoundError:
            raw = b""
        doc, errors = _parse_config(raw)
        return raw, doc, errors

    def _read(self) -> tuple[bytes, Any, list[str]]:
        entry = self._entry()
        # Read-only callers get a copy so a cached document is never mutated.
        return entry.raw, copy.deepcopy(entry.doc), list(entry.errors)

    def read(self) -> dict[str, Any]:
        entry = self._entry()
        if entry.computed is not None:
            revision, values, errors = entry.computed
        else:
            with entry.lock:
                if entry.computed is None:
                    entry.computed = self._compute(entry)
            revision, values, errors = entry.computed
        return {"revision": revision, "values": copy.deepcopy(values),
                "defaults": copy.deepcopy(DEFAULTS), "schema": copy.deepcopy(SCHEMA), "errors": list(errors)}

    def _compute(self, entry: _ConfigEntry) -> tuple[str, dict[str, Any], list[str]]:
        raw, doc, parse_errors = entry.raw, entry.doc, entry.errors
        errors = list(parse_errors)
        values = copy.deepcopy(DEFAULTS)
        for section, keys in DEFAULTS.items():
            table = doc.get(section, {})
            if not isinstance(table, dict):
                errors.append(f"{section}: expected a table")
                continue
            legacy = {"use_my_chrome", "always_allow_chrome"} if section == "browser" else ({"lfm_warm"} if section == "manager" else set())
            for unknown in table.keys() - keys.keys() - legacy - ({"servers"} if section in ("mcp", "lsp") else set()):
                errors.append(f"{section}.{unknown}: unknown setting")
            for key in keys:
                if key in table:
                    value = table[key]
                    if (section, key) == ("tools", "permission"):
                        # Valid rules still apply when one is wrong: a typo must not drop a deny rule.
                        from .permissions import parse_rules
                        plain = _plain(value)
                        problems = parse_rules(plain)[1] if isinstance(plain, dict) else ["expected a table"]
                        errors.extend(f"tools.permission: {problem}" for problem in problems)
                        if isinstance(plain, dict):
                            values[section][key] = plain
                    elif (section, key) == ("manager", "cascade_extra_body"):
                        plain = _plain(value)
                        if isinstance(plain, dict) and _valid(section, key, plain):
                            values[section][key] = plain
                        else:
                            errors.append(f"{section}.{key}: invalid value")
                    elif (section, key) == ("wake", "acknowledgements"):
                        normalized = normalize_wake_acknowledgements(_plain(value))
                        if normalized is not None:
                            values[section][key] = normalized
                        else:
                            errors.append(f"{section}.{key}: invalid value")
                    elif (section, key) == ("manager", "mode") and value == "lfm":
                        log.warning('manager.mode = "lfm" is no longer supported; using %s', DEFAULTS["manager"]["mode"])
                        values[section][key] = DEFAULTS["manager"]["mode"]
                    elif _valid(section, key, value):
                        values[section][key] = value.unwrap() if hasattr(value, "unwrap") else value
                    else:
                        errors.append(f"{section}.{key}: invalid value")
        browser = doc.get("browser")
        if isinstance(browser, dict) and "always_allow_user" not in browser:
            old = browser.get("always_allow_chrome", browser.get("use_my_chrome", False))
            if isinstance(old, bool):
                values["browser"]["always_allow_user"] = old
        # `[workers]` is canonical; `[zmx]` is its alias. A key written in the canonical table wins, and the
        # alias projection keeps older clients seeing the value they understand.
        doc_workers = doc.get("workers") if isinstance(doc.get("workers"), dict) else {}
        doc_zmx = doc.get("zmx") if isinstance(doc.get("zmx"), dict) else {}
        for key in DEFAULTS["workers"]:
            if key in doc_workers:
                value = values["workers"][key]
            elif key in doc_zmx:
                value = values["zmx"][key]
            else:
                value = DEFAULTS["workers"][key]
            if key == "claude_backend":
                value = "cli" if value == "zmx" else value
                values["zmx"][key] = "zmx" if value == "cli" else value
            values["workers"][key] = value
            if key != "claude_backend":
                values["zmx"][key] = value
        mcp = doc.get("mcp", {})
        if isinstance(mcp, dict) and isinstance(mcp.get("servers", {}), dict):
            values["mcp"]["servers"] = _mask(_plain(mcp.get("servers", {})))
        else:
            errors.append("mcp.servers: expected a table")
        lsp = doc.get("lsp", {})
        if isinstance(lsp, dict) and isinstance(lsp.get("servers", {}), dict):
            values["lsp"]["servers"] = _mask(_plain(lsp.get("servers", {})))
        else:
            errors.append("lsp.servers: expected a table")
        hooks_table = doc.get("hooks", {})
        if isinstance(hooks_table, dict):
            from .hooks import parse_hooks
            plain_hooks = _plain(hooks_table)
            values["hooks"] = plain_hooks
            errors.extend(parse_hooks(plain_hooks)[1])
        else:
            errors.append("hooks: expected a table")
        if values["manager"]["mode"] == "pipeline":
            values["manager"]["mode"] = "duplex"
        return hashlib.sha256(raw).hexdigest(), values, errors

    def mcp_modes(self) -> tuple[bool, int]:
        """`(full_definitions, max_listed_tools)`; a wrong value falls back to its default."""
        values = self.read()["values"]["mcp"]
        return bool(values["full_definitions"]), int(values["max_listed_tools"])

    def mcp_servers(self) -> dict[str, Any]:
        """`[mcp.servers]` as plain values with secrets intact, for the daemon's own use (never served)."""
        _, doc, _ = self._read()
        table = doc.get("mcp", {})
        servers = table.get("servers", {}) if isinstance(table, dict) else {}
        plain = _plain(servers)
        return plain if isinstance(plain, dict) else {}

    def lsp_servers(self) -> dict[str, Any]:
        """`[lsp.servers]` from the user's own config with values intact (never served)."""
        _, doc, _ = self._read()
        table = doc.get("lsp", {})
        servers = table.get("servers", {}) if isinstance(table, dict) else {}
        plain = _plain(servers)
        return plain if isinstance(plain, dict) else {}

    def _write_doc(self, doc: Any) -> None:
        self.path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        temp = self.path.parent / f".config-{secrets.token_hex(6)}.tmp"
        fd = os.open(temp, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                handle.write(tomlkit.dumps(doc))
            os.replace(temp, self.path)
            self._invalidate()
        finally:
            temp.unlink(missing_ok=True)

    def edit_mcp_server(self, name: str, entry: dict[str, Any] | None, *, create: bool = False) -> None:
        """Add (`create`), replace or (entry None) remove one `[mcp.servers.<name>]` table.

        A `********` in a replacement keeps the stored secret, as in a PATCH. Raises KeyError when the
        server is missing and ValueError when an add names an existing one. The caller holds the config lock.
        """
        _, doc, errors = self._fresh()
        if errors:
            raise ValueError("cannot edit invalid TOML")
        mcp = doc.get("mcp")
        if mcp is None:
            mcp = doc["mcp"] = tomlkit.table()
        if not isinstance(mcp, dict):
            raise TypeError("mcp must be a table")
        servers = mcp.get("servers")
        if servers is None:
            servers = mcp["servers"] = tomlkit.table()
        if not isinstance(servers, dict):
            raise TypeError("mcp.servers must be a table")
        if create and name in servers:
            raise ValueError(f"an MCP server named {name} already exists")
        if not create and name not in servers:
            raise KeyError(name)
        if entry is None:
            del servers[name]
        else:
            entry = _restore(entry, _plain(servers[name]) if name in servers else {})
            try:
                servers[name] = entry
            except (TypeError, ValueError) as exc:
                raise ValueError(f"MCP server {name} cannot be represented in TOML") from exc
        self._write_doc(doc)

    def set_lsp_server_enabled(self, language: str, enabled: bool) -> dict[str, Any]:
        """Write only `[lsp.servers.<language>] enabled`. The caller holds the config lock."""
        _, doc, errors = self._fresh()
        if errors:
            raise ValueError("cannot edit invalid TOML")
        table: Any = doc
        for key in ("lsp", "servers", language):
            child = table.get(key)
            if child is None:
                if isinstance(table, tomlkit.items.InlineTable):
                    table[key] = tomlkit.inline_table()
                else:
                    table[key] = tomlkit.table(is_super_table=key != language)
                child = table[key]
            if not isinstance(child, dict):
                raise TypeError(f"lsp.servers.{language} must be a table")
            table = child
        table["enabled"] = enabled
        self._write_doc(doc)
        return self.read()

    def patch(self, revision: str, set_values: dict[str, Any], unset: list[str]) -> dict[str, Any]:
        raw, doc, errors = self._fresh()
        if hashlib.sha256(raw).hexdigest() != revision:
            raise ConfigConflict("config revision changed")
        if errors:
            raise ValueError("cannot edit invalid TOML")
        # The `[zmx]` spelling is an alias: both clients' paths write the canonical `[workers]` table.
        set_values = {self._canonical(path): value for path, value in set_values.items()}
        unset = [self._canonical(path) for path in unset]
        mcp_value = set_values.pop("mcp.servers", None)
        if mcp_value is not None:
            if not isinstance(mcp_value, dict) or not all(isinstance(v, dict) for v in mcp_value.values()):
                raise ValueError("mcp.servers: expected named server objects")
            mcp_value = _restore(mcp_value, doc.get("mcp", {}).get("servers", {}))
        for path, value in set_values.items():
            if path == "wake.acknowledgements":
                value = normalize_wake_acknowledgements(value)
                if value is None:
                    raise ValueError("invalid setting: wake.acknowledgements")
                set_values[path] = value
            if path == "manager.mode" and value not in ("duplex", "live", "cascade"):
                raise ValueError("invalid setting: manager.mode")
            if path == "workers.claude_backend" and value != "sdk":
                raise ValueError("PTY · Claude Code external workers are no longer available")
            parts = path.split(".")
            if len(parts) != 2 or parts[0] not in DEFAULTS or parts[1] not in DEFAULTS[parts[0]] or not _valid(*parts, value):
                raise ValueError(f"invalid setting: {path}")
        for path in unset:
            parts = path.split(".")
            if len(parts) != 2 or parts[0] not in DEFAULTS or parts[1] not in DEFAULTS[parts[0]]:
                raise ValueError(f"invalid setting: {path}")
        if set_values.get("workers.claude_backend") == "zmx":
            set_values["workers.claude_backend"] = "cli"  # store the canonical value, not the alias
        for path, value in set_values.items():
            section, key = path.split(".")
            if section not in doc:
                doc[section] = tomlkit.table()
            if not isinstance(doc[section], dict):
                raise TypeError(f"{section}: expected a table")
            doc[section][key] = value
        for path in unset:
            section, key = path.split(".")
            if isinstance(doc.get(section), dict):
                doc[section].pop(key, None)
            if section == "workers" and isinstance(doc.get("zmx"), dict):
                doc["zmx"].pop(key, None)
        if mcp_value is not None:
            if "mcp" not in doc:
                doc["mcp"] = tomlkit.table()
            doc["mcp"]["servers"] = mcp_value
        self._write_doc(doc)
        return self.read()

    @staticmethod
    def _canonical(path: str) -> str:
        section, _, key = path.partition(".")
        return f"workers.{key}" if section == "zmx" else path


def import_mcp(path: Path, config: ConfigFile | None = None) -> list[str]:
    """Import the supported MCP wrapper maps, retaining each dialect's entry."""
    source = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(source, dict):
        raise TypeError("MCP document must be an object")
    entries: dict[str, Any] = {}
    for wrapper in ("servers", "mcpServers", "mcp", "context_servers"):
        servers = source.get(wrapper, {})
        if not isinstance(servers, dict):
            raise TypeError(f"{wrapper} must be an object")
        for name, entry in servers.items():
            if name in entries:
                raise ValueError(f"duplicate MCP server: {name}")
            if not name or not isinstance(entry, dict):
                raise ValueError("MCP server entries must be named objects")
            entries[name] = entry
    if not entries:
        raise ValueError("no MCP servers found")
    config = config or ConfigFile()
    raw, doc, errors = config._fresh()
    if errors:
        raise ValueError("cannot edit invalid TOML")
    if "mcp" not in doc:
        doc["mcp"] = tomlkit.table()
    mcp = doc["mcp"]
    if not isinstance(mcp, dict):
        raise TypeError("mcp must be a table")
    if "servers" not in mcp:
        mcp["servers"] = tomlkit.table()
    servers = mcp["servers"]
    if not isinstance(servers, dict):
        raise TypeError("mcp.servers must be a table")
    for name, entry in entries.items():
        if name in servers:
            raise ValueError(f"MCP server already exists: {name}")
        try:
            servers[name] = entry
        except (TypeError, ValueError) as exc:
            raise ValueError(f"MCP server {name} cannot be represented in TOML") from exc
    rendered = tomlkit.dumps(doc)
    if config._fresh()[0] != raw:
        raise ConfigConflict("config revision changed")
    config.path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    temp = config.path.parent / f".config-{secrets.token_hex(6)}.tmp"
    fd = os.open(temp, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(rendered)
        os.replace(temp, config.path)
        config._invalidate()
    finally:
        temp.unlink(missing_ok=True)
    return list(entries)
