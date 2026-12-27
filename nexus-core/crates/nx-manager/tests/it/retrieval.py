"""Build one database with the real Python store, then print what the Python Retriever answers."""
import json
import sys

from nexus.manager.retrieval import HandleRegistry, RankingContext, Retriever
from nexus.store import Store
from nexus.llmhub.types import Message, Text

NOW = 1_780_000_000.0
DAY = 86400.0
db_path, root = sys.argv[1], sys.argv[2]
from pathlib import Path
store = Store(Path(db_path))

projects = {}
for name in ("nexus", "notebooks", "Café Déjà"):
    path = f"{root}/{name}"
    import os
    os.makedirs(path, exist_ok=True)
    projects[name] = store.project_for_path(path, name=name)[0]

SESSIONS = [
    ("nexus", "Fix the sidebar overflow bug", 0.1, "the sidebar overflows when titles are long", "Fixed the overflow with ellipsis."),
    ("nexus", "Sidebar polish", 2.5, "tidy the sidebar spacing", "Adjusted padding in the rail."),
    ("notebooks", "Kernel restart bug", 0.5, "restarting the kernel loses variables", "The bug was a stale handle."),
    ("notebooks", "Export to PDF", 12.0, "export notebooks as pdf files", "PDF export works."),
    ("nexus", "OAuth token refresh", 45.0, "refresh tokens expire too early", "Extended the refresh window."),
    ("Café Déjà", "Menu translation", 1.0, "translate the café menu into French", "Traduction terminée."),
    ("nexus", "searchSession ranking evals", 0.2, "rank sessions for the manager", "Added evals for retrieval."),
    ("nexus", "Sidebar overflow again", 6.0, "overflow is back in the sidebar", "Reverted the ellipsis change."),
    ("nexus", "Voice latency investigation", 0.05, "why is speech so slow", "Warm the model first."),
    ("nexus", "", 0.3, "untitled work about websockets reconnect", "Reconnect with backoff."),
    ("notebooks", "Sidebar overflow", 0.9, "another overflow", "done"),
]
ids = []
for index, (project, title, age, asked, answered) in enumerate(SESSIONS):
    session = store.create_session(projects[project], title=title, agent="build", model="m")
    ids.append(session.id)
    store.append_message(session.id, Message("user", [Text(asked)]))
    store.append_message(session.id, Message("assistant", [Text(answered)]))
    if index % 3 == 0:
        store.set_topic(session.id, f"work on {asked}", 1)
    updated = NOW - age * DAY
    with store.db:
        store.db.execute("update session set updated = ? where id = ?", (updated, session.id))
store.set_tree_archived(ids[1], True)
with store.db:
    store.db.execute("update session set updated = ? where id = ?", (NOW - 2.5 * DAY, ids[1]))
store.backfill_final_answers(limit=1000)

states = {ids[0]: "needs_approval", ids[2]: "working", ids[3]: "idle", ids[6]: "needs_answer"}
context = dict(needs_attention=[ids[0]], on_screen_session=ids[7], on_screen_project="notebooks",
               recently_discussed=[ids[2]], project_in_focus=f"{root}/nexus")

QUERIES = [
    {},
    {"query": "sidebar overflow"},
    {"query": "find me the sidebar one"},
    {"query": "over"},
    {"query": "sidebr overflw"},
    {"query": "the bug"},
    {"query": "bug in notebooks"},
    {"query": "sidebar in notebooks"},
    {"query": "cafe deja menu"},
    {"query": "kernal restart"},
    {"query": "oauth refresh"},
    {"query": "search session"},
    {"query": "websockets"},
    {"query": "speech latency"},
    {"query": "zzzz nothing here"},
    {"query": "sidebar", "limit": 1},
    {"query": "sidebar", "limit": 99},
    {"query": "sidebar", "include_archived": False},
    {"query": "sidebar", "project": "nexus"},
    {"query": "", "project": "Café Déjà"},
    {"query": "", "state": "archived"},
    {"query": "", "state": "Working", "states": True},
    {"query": "bug", "states": True, "context": True},
    {"query": "overflow", "context": True},
    {"query": "", "since": NOW - 2 * DAY},
    {"query": "export", "since": NOW - 2 * DAY},
    {"query": "", "widen": False},
    {"query": "x", "project": "nope"},
    {"query": "x", "state": "bogus"},
    {"query": "x", "state": "idle"},
]

handles = HandleRegistry()
retriever = Retriever(store, clock=lambda: NOW, handles=handles)
answers = []
for case in QUERIES:
    args = dict(case)
    query = args.pop("query", "")
    if args.pop("states", None):
        args["states"] = states
    if args.pop("context", None):
        args["context"] = RankingContext(**context)
    try:
        result = retriever.find_sessions(query, **args)
        answers.append({"result": result.as_dict(include_ids=True), "lines": result.describe_lines()})
    except Exception as exc:
        answers.append({"error": str(exc)})
store.close()
print(json.dumps({"now": NOW, "queries": QUERIES, "states": states, "context": context, "answers": answers}))
