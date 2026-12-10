import json
import os
import sqlite3
import subprocess
import time
from pathlib import Path


def test_report_reads_inserted_tool_results(tmp_path):
    db = sqlite3.connect(tmp_path / "nexus.db")
    db.executescript("""
        create table message (session_id text, parts text, created real);
        create table turn_tool (session_id text, turn_id text, call_id text, name text,
                                output text, is_error integer, started real);
    """)
    now = time.time()
    result = [{"type": "tool_result", "call_id": "c", "output": "[... clipped ...]"}]
    db.execute("insert into message values (?, ?, ?)", ("s", json.dumps(result), now))
    db.execute("insert into turn_tool values (?, ?, ?, ?, ?, ?, ?)", ("s", "t", "c", "code", None, 1, now))
    db.commit()
    db.close()
    script = Path(__file__).resolve().parents[2] / "scripts" / "code-usage-report"
    report = subprocess.run([str(script)], env={**os.environ, "NEXUS10_HOME": str(tmp_path)},
                            capture_output=True, text=True, check=True).stdout
    assert "Code errors: 1 / 1 (100.0%)" in report
    assert "clipping notice: 1 / 1 (100.0%)" in report
    size = len(result[0]["output"].encode())
    assert f"{size} / {size} (100.0%)" in report
