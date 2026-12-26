#!/usr/bin/env python3
"""Write PORTING.md: every function of the six Python files with its Rust place or `missing`.

Only files that `src/lib.rs` declares are compiled, so only they can hold a ported function. A function counts
only when PORTED names its Rust counterpart, and the script fails if that counterpart is not there.
"""
import ast
import re
from pathlib import Path

CRATE = Path(__file__).resolve().parent
PYTHON = CRATE.parents[1] / "nexus"
FILES = ("runtime", "loop", "recovery", "continuation", "handoff_tail", "checks")

# Python qualified name -> (Rust file, Rust fn, note). A note means the port is partial.
LOOP = "agent_loop.rs"
PORTED = {
    "loop": {
        "merge_steering": (LOOP, "merge_steering", ""),
        "Agent.__init__": (LOOP, "new", ""),
        "Agent.request": (LOOP, "request", ""),
        "Agent._add": (LOOP, "add", ""),
        "Agent._refresh": (LOOP, "call_tools", ""),
        "Agent._fire": (LOOP, "fire", ""),
        "Agent._flush_notes": (LOOP, "flush_notes", ""),
        "Agent.turn": (LOOP, "turn", ""),
        "Agent._run_concurrent": (LOOP, "call_tools", ""),
        "Agent._settle": (LOOP, "call_tools", ""),
        "Agent._stream_with_retry": (LOOP, "stream_with_retry", ""),
        "Agent._budget_error": (LOOP, "budget_error", ""),
        "Agent._budget_notice": (LOOP, "turn", ""),
        "Agent.execute_tool": (LOOP, "execute", ""),
        "Agent._remaining_tool_seconds": (LOOP, "bounded", ""),
        "Agent._execute_tool": (LOOP, "execute", ""),
        "Agent._tool": (LOOP, "tool", ""),
        "Agent.run_nested_tool": (LOOP, "run_nested", ""),
        "Agent._run": (LOOP, "run", ""),
        "_parse_args": (LOOP, "parse_args", ""),
    },
    "runtime": {
        "Runtime.__init__": ("lib.rs", "new", "partial: store, bus, inputs, kernels, jobs, retention, locks"),
        "Runtime.start_maintenance": ("lib.rs", "start_maintenance", ""),
        "Runtime.shutdown": ("lib.rs", "shutdown",
                             "partial: no interrupt bookkeeping; no checks, MCP manager, browser, firecrawl, LSP"),
        "Runtime.interrupt": ("turn.rs", "stop_turn", "partial: only cancels the task and waits"),
    },
}


# Projects, sessions, models, tools, snapshots and workspace (runtime.py 619-2287 and the session operations).
SECTIONS = {
    "turn.rs": "_publish_message=publish_message _apublish_message=apublish_message",
    "policy.rs": "_forward_notice=forward_notice _notify=notify_session",
    "idempotency.rs": "mutation_lock replay_mutation record_mutation begin_external_mutation finish_external_mutation discard_mutation",
    "projects.rs": "open_project project project_mcp project_mcp_by_path project_mcp_summary project_mcp_row restart_project_mcp update_project rename_project move_project remove_project _delete_sessions_batched=delete_rows_batched _complete_delete=delete_project delete_project",
    "sessions.rs": "_worker_ref=worker_ref _guard_worker_model=guard_worker_model _save_worker=save_worker sessions_json session_json=session_json_with _worktree_request=worktree_request _resolved=session_json_with _session_busy=busy_in session_busy _spent_tokens=tokens_spent _switches=switches session fork_message _draft_compose=draft_compose parent_of in_tree tree _depth=depth _plan_session=plan create_session _insert_session=insert_session _plan_new_session=plan_new_session _switch_notices=switch_notices create_session_ready connect_mcp _tool_notice=tool_notice _agent_notice=agent_notice update_session activate_workspace_tools delete_session _publish_tombstones=publish_tombstones archive_session _fire_session_end=fire_session_end archive_stale_sessions archive_stale_sessions_async _root=plan",
    "models.rs": "agents resolve_model resolve_effort subagent_models",
    "preferences.rs": "_agent_model_key=agent_model_key _agent_effort_key=agent_effort_key remembered_model _model_effort_key=model_effort_key remembered_effort remember_effort model_effort remember_model remember_agent remembered_agent",
    "registry.rs": "_registry=registry_specs granted_tool_names builtin_names extensions skills=skill_set switchable mcp_servers _mcp_connection=mcp_scope _mcp_scope=mcp_scope _mcp_targets=mcp_targets _mcp_collision=mcp_collision enabled_tool_names enabled_names effective_tool_names is_child _session_spec=session_definition _fork_definition=fork_definition _message_definition=message_definition _list_definition=list_definition _inspect_definition=inspect_definition _escalate_definition=escalate_definition _definition=definition default_disabled check_tool_names",
    "snapshots.rs": "_skills_at_start=skills_at_start _mcp_at_start=mcp_at_start _build_snapshot=build_snapshot snapshot_for starting_for snapshot_json _sync_tool_definitions=sync_tool_definitions _extras=extras",
    "workspace.rs": "shell _check_removing_worktree=check_removing_worktree _move_instructions=move_instructions _describe_directory_change=describe_directory_change change_directory _apply_pending_directory=apply_pending_directory _apply_directory_change=apply_directory_change _worktree_notify=worktree_notify list_worktrees list_project_worktrees git_live_sessions create_worktree worktree_removal_blocker delete_worktree review_worktree integrate_worktree _worktree_tool=worktree_tool",
}
for _file, _names in SECTIONS.items():
    for _name in _names.split():
        _python, _, _rust = _name.partition("=")
        PORTED["runtime"][f"Runtime.{_python}"] = (_file, _rust or _python, "")


# Running a turn (runtime.py 3843-4362 and 5231-6377). A third element is a note: the port is partial.
TURNS = {
    "assembly.rs": "_root=root _refresh_call=refresh_call _model_ref=model_ref",
    "policy.rs": "_start_job=start_job _job_finished=job_finished _deliver_job_notice=deliver_job_notice _job_session=job_session _job_root=job_root _job_notice=job_notice _cache_warming_enabled=cache_warming_enabled _cache_warmer=cache_dispatch _stop_cache_warmer=stop_cache_warmer _cache_waiting=cache_waiting _cache_dispatch=cache_dispatch _run_cache_refresh=run_cache_refresh _btw_budget=btw_budget",
    "prompt.rs": "prompt interrupt_prompt interrupt_input _start_input=start_input release_input _resume_marker=resume_marker _clear_resume_state=clear_resume_state _resume_marked_session=resume_marked_session _continuation_link=continuation_link _begin_continuation=begin_continuation _resume_interrupted_descendants=resume_interrupted_descendants continue_session turn_summaries turn_summaries_async=turn_summaries _overlay_live=complete_turns open_session older_history open_session_async=open_session older_history_async=older_history mark_seen _begin_turn=begin_turn",
    "turn.rs": "publish_turn_summary _flush_disk_full_prompt=flush_disk_full_prompt _fail=fail _pending_approval_calls=pending_approval_calls _close_dangling_calls=close_dangling_calls interrupt _cancel=stop_turn",
}
for _file, _names in TURNS.items():
    for _name in _names.split():
        _python, _, _rust = _name.partition("=")
        PORTED["runtime"][f"Runtime.{_python}"] = (_file, _rust or _python, "")
PORTED["runtime"] |= {
    "Runtime._agent": ("assembly.rs", "agent",
                       "partial: browser, session, fork, message, automation and workspace tools, skills, MCP, LSP kernel "
                       "function are error tools or absent; no external workers or Manager"),
    "Runtime._hook_runner": ("assembly.rs", "agent", ""),
    "Runtime._run": ("turn.rs", "run_turn", "partial"),
    "Runtime._close_dangling_calls": ("turn.rs", "close_dangling_calls", "partial: no sub-agent wording"),
    "Runtime._check_turn_start": ("prompt.rs", "check_turn_start",
                                  "partial: no handing-off exception; see check_turn_start_with"),
    "Runtime.recover": ("recovery.rs", "recover", ""),
    "Runtime._recover_handoffs": ("recovery.rs", "recover_handoffs", ""),
    "Runtime._oneshot_request": ("oneshot.rs", "oneshot_request", ""),
    "Runtime._record_oneshot": ("oneshot.rs", "record_oneshot", ""),
    "Runtime.btw": ("oneshot.rs", "btw", ""),
    "Runtime.btw_state": ("oneshot.rs", "btw_state", ""),
    "Runtime._titled": ("oneshot.rs", "titled", ""),
    "Runtime._retitle": ("oneshot.rs", "retitle", ""),
    "Runtime.recording_title": ("oneshot.rs", "recording_title", ""),
    "Runtime._handoff_disabled": ("handoff.rs", "handoff_disabled", ""),
    "Runtime.handoff": ("handoff.rs", "handoff",
                        "partial: a dropped handoff task does not cancel or clear live state"),
    "Runtime._settle_handoff_stopped": ("handoff.rs", "settle_handoff_stopped", ""),
    "Runtime._fail_handoff": ("handoff.rs", "fail_handoff", ""),
    "Runtime._handoff_truth": ("handoff.rs", "handoff_truth", ""),
    "Runtime.stop_handoff": ("handoff.rs", "stop_handoff", ""),
    "Runtime.remove_handoff": ("handoff.rs", "remove_handoff", ""),
    "Runtime._handoff_candidates": ("handoff.rs", "handoff_candidates", ""),
    "Runtime._carry_entry": ("handoff.rs", "carry_entry", ""),
    "Runtime._apply_handoff_carry": ("handoff.rs", "apply_handoff_carry", ""),
    "Runtime._auto_handoff": ("handoff.rs", "auto_handoff", ""),
    "Runtime._move_to_continuation": ("handoff.rs", "move_to_continuation", ""),
    "_HandoffRun.__init__": ("handoff.rs", "new", ""),
}

PORTED["recovery"] = {
    "Recovery.run": ("recovery.rs", "run", ""),
    "Recovery._session_exists": ("recovery.rs", "session_exists", ""),
    "Recovery._event_keys": ("recovery.rs", "has_event", ""),
    "Recovery._external": ("recovery.rs", "external", ""),
    "Recovery._transcript_tail": ("recovery.rs", "transcript_tail", ""),
    "Recovery._probe_open_jobs": ("recovery.rs", "probe_open_jobs", ""),
    "Recovery._close_lost_bash_jobs": ("recovery.rs", "close_lost_bash_jobs", ""),
    "Recovery._prepare_legacy": ("recovery.rs", "prepare_legacy", ""),
    "Recovery._recover": ("recovery.rs", "recover", ""),
    "Recovery._publish_message": ("recovery.rs", "publish_message", ""),
    "Recovery._publish_unnannounced_messages": ("recovery.rs", "publish_unannounced_messages", ""),
    "Recovery._finish_completed": ("recovery.rs", "finish_completed", ""),
    "Recovery._restore_completed_response": ("recovery.rs", "restore_completed_response", ""),
    "Recovery._close_tool_calls": ("recovery.rs", "close_tool_calls", ""),
    "Recovery._cancel_waits": ("recovery.rs", "cancel_waits", ""),
    "Recovery._losses": ("recovery.rs", "losses", ""),
    "Recovery._notice": ("recovery.rs", "notice", ""),
    "Recovery._notice_text": ("recovery.rs", "notice_text", ""),
    "Recovery._finish_worker_record": ("recovery.rs", "finish_worker_record", ""),
    "Recovery._publish_idle": ("recovery.rs", "publish_idle", ""),
    "Recovery._publish_recovered": ("recovery.rs", "publish_recovered", ""),
    "_media": ("recovery.rs", "media", ""),
    "classify_call": ("recovery.rs", "classify_call", ""),
    "question_answers": ("recovery.rs", "question_answers", ""),
    "open_questions": ("recovery.rs", "open_questions", ""),
    "open_approvals": ("recovery.rs", "open_approvals", ""),
    "_request_summary": ("recovery.rs", "request_summary", ""),
}

PORTED["continuation"] = {
    "Reconciliation.json": ("continuation.rs", "json", ""),
    "predecessor": ("continuation.rs", "predecessor", ""),
    "unresolved_calls": ("continuation.rs", "unresolved_calls", ""),
    "reconcile": ("continuation.rs", "reconcile", ""),
    "_notice_text": ("continuation.rs", "notice_text", ""),
}

PORTED["handoff_tail"] = {
    "_clean": ("handoff_tail.rs", "clean", ""),
    "_units": ("handoff_tail.rs", "units", ""),
    "select_tail": ("handoff_tail.rs", "select_tail", ""),
}

PORTED["checks"] = {
    "parse": ("checks.rs", "parse", ""),
    "_strip": ("checks.rs", "strip", ""),
    "recognize_words": ("checks.rs", "recognize_words", ""),
    "narrowing": ("checks.rs", "narrowing", ""),
    "_harmless": ("checks.rs", "harmless", ""),
    "find": ("checks.rs", "find", ""),
    "_hidden_by": ("checks.rs", "hidden_by", ""),
    "_from_codes": ("checks.rs", "from_codes", ""),
    "judge": ("checks.rs", "judge", ""),
    "project_checks": ("checks.rs", "project_checks", ""),
    "fingerprint": ("checks.rs", "fingerprint", ""),
    "_move": ("checks.rs", "moved_to", ""),
    "Pending.discard": ("checks.rs", "discard", ""),
    "Pending.finish": ("checks.rs", "finish", ""),
    "Pending.judged": ("checks.rs", "judged", ""),
    "Pending.save": ("checks.rs", "save", ""),
    "_covers": ("checks.rs", "covers", ""),
    "_current": ("checks.rs", "current", ""),
    "Checks.begin": ("checks.rs", "begin", ""),
    "Checks.job_finished": ("checks.rs", "job_finished", ""),
    "Checks.turn_started": ("checks.rs", "turn_started", ""),
    "Checks.ready": ("checks.rs", "ready", ""),
    "Checks.turn_finished": ("checks.rs", "turn_finished", ""),
    "Checks.rollup": ("checks.rs", "rollup", ""),
    "Checks.attach": ("checks.rs", "attach", ""),
    "Checks._latest_turn": ("checks.rs", "latest_turn", ""),
    "Checks.latest": ("checks.rs", "latest", ""),
    "Checks._signature": ("checks.rs", "signature", ""),
    "Checks.watch": ("checks.rs", "watch", ""),
    "Checks._poll": ("checks.rs", "poll", ""),
    "Checks.stop": ("checks.rs", "stop", ""),
    "Checks._load": ("checks.rs", "load", ""),
    "Checks._tree_sessions": ("checks.rs", "tree_sessions", ""),
    "Checks._now": ("checks.rs", "now", ""),
}


def python_functions(path: Path):
    """(qualified name, lines) of module functions and methods; nested functions belong to their parent."""
    def walk(body, prefix):
        for node in body:
            if isinstance(node, ast.ClassDef):
                yield from walk(node.body, f"{prefix}{node.name}.")
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                start = min([node.lineno, *(d.lineno for d in node.decorator_list)])
                yield f"{prefix}{node.name}", node.end_lineno - start + 1
    yield from walk(ast.parse(path.read_text()).body, "")


def defines(source: str, name: str) -> bool:
    return re.search(rf"\bfn {name}\b", source) is not None


def main() -> None:
    lib = (CRATE / "src/lib.rs").read_text()
    compiled = {"lib.rs", *(f"{m}.rs" for m in re.findall(r"^(?:pub )?mod (\w+);", lib, re.M) if m != "tests")}
    sources = {p.name: p.read_text() for p in (CRATE / "src").glob("*.rs")}
    drafts = sorted(set(sources) - compiled - {"tests.rs"})
    summary, sections = [], []
    for module in FILES:
        done = partial = missing = done_lines = partial_lines = missing_lines = 0
        rows = []
        table = dict(PORTED.get(module, {}))
        for name, lines in python_functions(PYTHON / f"{module}.py"):
            if name in table:
                file, fn, note = table.pop(name)
                if file not in compiled or not defines(sources[file], fn):
                    raise SystemExit(f"{module}.{name}: no fn {fn} in a compiled {file}")
                place = f"`{file}::{fn}`" + (f" ({note})" if note else "")
                if note:
                    partial, partial_lines = partial + 1, partial_lines + lines
                else:
                    done, done_lines = done + 1, done_lines + lines
            else:
                short = name.rsplit(".", 1)[-1].lstrip("_")
                found = [f for f in drafts if short != "init" and defines(sources[f], short)]
                place = "missing" + (f" (unchecked draft: {', '.join(found)})" if found else "")
                missing, missing_lines = missing + 1, missing_lines + lines
            rows.append(f"| `{name}` | {lines} | {place} |")
        if table:
            raise SystemExit(f"{module}: not in the Python file: {sorted(table)}")
        summary.append(f"| {module}.py | {done} ({done_lines}) | {partial} ({partial_lines}) "
                       f"| {missing} ({missing_lines}) |")
        sections.append(f"## {module}.py\n\n| Python | Lines | Rust |\n| --- | ---: | --- |\n" + "\n".join(rows))
    text = [
        "# Porting state of nx-runtime",
        "Generated by `gen_porting.py`; do not edit.",
        "Functions (lines). A nested function counts with the function around it.",
        "| File | Ported | Partial | Missing |\n| --- | ---: | ---: | ---: |\n" + "\n".join(summary),
        "Uncompiled drafts in `src/` (not part of the crate): " + ", ".join(drafts) + ".",
        *sections,
    ]
    (CRATE / "PORTING.md").write_text("\n\n".join(text) + "\n")
    print("\n".join(summary))


if __name__ == "__main__":
    main()
