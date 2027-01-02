# 15 — Say "root agent / sub agent / sub-sub agent", never "parent / child", to the model

**Wave B** (Core; after 14, same file `nexus-core/nexus/runtime.py` — give it to 14's agent as a second task or
start it after 14 merges). User request (2026-12-20): "remove the word child and parent from the system prompts and
tool descriptions. It should just be root agent and sub agent and sub sub agent."

## Scope

Everything the **model reads**:
- Built-in agent prompts: `nexus-core/nexus/builtin_agents/{orchestrate,build,quick,scout}.md` (24, 4, 3, 2
  occurrences of child/parent/children on 2026-12-20).
- Tool definitions and parameter descriptions: `session`, `fork`, `message_session`, `list_session`,
  `inspect_session`, escalate, etc. (`runtime.py` ~1080–1260, e.g. `_message_definition` l.1186: "If the child is
  working…", "What to tell the child").
- Injected notices and tool results the model receives: e.g. `runtime.py:1129, 1169, 1211, 4378, 4394–4399, 4468`,
  `_message_child` / `_list_children` / `_inspect_child` return strings ("message only children you launched"), child
  reports, the sub agent's own system-prompt additions telling it who launched it, size footers ("Sub agent size"),
  Manager prompts (`nexus-core/nexus/manager/`) if they say child/parent.
- Find them all: `grep -rn -i "\bchild\|\bchildren\|\bparent" nexus-core/nexus --include=*.py --include=*.md` and
  keep only strings that reach a model (prompts, descriptions, `ToolError` messages, notices, reports). There are
  ~517 matches in `runtime.py` alone — most are identifiers and comments; those stay.

## Vocabulary (decided)

- **root agent** — the session the user talks to (top of the tree).
- **sub agent** — a session launched by the root agent; **sub-sub agent** — launched by a sub agent; deeper levels:
  "sub agent of a sub agent" is fine, or "nested sub agent".
- Referring upward from a sub agent: "the agent that launched you" (it may be the root agent or a sub agent); never
  "parent".
- Referring downward: "your sub agents"; plural of the old "children" is "sub agents".
- "fork" stays (it is a different thing); a fork is "a fork of you".
- Keep the spelling consistent: "sub agent" (two words, as the tool descriptions already use).

## Out of scope

Code identifiers, function/variable names, API fields (`parent_id`, `children`), event names, database columns,
comments, docs for developers, and the clients' UI text — no renames. Report UI strings that say child/parent to the
user as a possible follow-up; do not change them.

## Prefix rule

These strings are part of the request prefix (system prompt, tool definitions). Changing them in code is fine; make
sure nothing changes them during a running session (they are fixed per session, as today).

## Done when

- The grep above, filtered to model-facing strings, finds no child/parent/children; a test asserts the rendered tool
  definitions and built-in agent prompts contain none of those words (whole-word, case-insensitive).
- Core tests (`uv run pytest -q`) and ruff green; snapshot/golden tests updated deliberately.
- `docs/` pages that quote these prompts updated; merged.

## Landed (2026-12-20, Prime `p24-14`)

State: **Done**.

- Model-facing text now says root agent / sub agent / "the agent that launched you": built-in prompts
  (`orchestrate.md`, `build.md`, `quick.md`, `scout.md` and their catalog descriptions), all control-tool
  definitions (`session`, `fork`, `message_session`, `list_session`, `inspect_session`, `escalate`, `code`,
  `automation`, `notify`, workspace tools, skill/MCP), the attention notice, control-tool `ToolError`/`Conflict`
  texts, external-worker refusals, and the fork marker ("You are a fork of session <id>"). Docs quoting changed
  strings updated (`docs/agents.md`, `docs/tools.md`, `docs/external-workers.md`).
- `tests/test_agents.py::test_model_facing_text_never_says_child_or_parent` asserts every rendered tool
  definition and all built-in prompts/descriptions contain no whole-word child/children/parent. Existing
  assertions on changed texts updated deliberately (`test_agents.py`, `test_children.py`, `test_fork.py`).
  Identifiers, API fields, comments, developer docs and client UI text are unchanged.
- Possible follow-up (not changed): user-facing text still says child/parent in `nexus-core/nexus/config.py`
  descriptions, `nexus-core/nexus/export.py` markdown headers ("Parent:", "Children:"), and
  `nexus-core/nexus/cli.py` ("back to the parent session").
