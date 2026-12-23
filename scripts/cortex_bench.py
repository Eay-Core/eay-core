"""Cortex on/off benchmark against a running eay-gateway.

Asks each question twice (Cortex on, then `x-eay-cortex: off`) inside one project and records
correctness, turns, file reads, cortex tool calls and total input tokens per run (from the
gateway's own usage and cortex_runs tables). Requests run one at a time so token sums are exact.

Usage:  EAY_BENCH_PROJECT=prj_... python3 -I scripts/cortex_bench.py <label> <model> [repeats]
Output: one JSON line per request in $EAY_BENCH_OUT (default /tmp/cortex-bench/results.jsonl).

QUESTIONS are location questions verified against this repo; update them when the code moves.
"""
import json
import sqlite3
import sys
import time
import urllib.request
import uuid
from pathlib import Path

import os

GW = os.environ.get("EAY_BENCH_GATEWAY", "http://127.0.0.1:20129")
PROJECT = os.environ.get("EAY_BENCH_PROJECT", "")
DB = Path(os.environ.get("EAY_GATEWAY_DATA_DIR", str(Path.home() / ".eay-gateway"))) / "gateway.db"
OUT = Path(os.environ.get("EAY_BENCH_OUT", "/tmp/cortex-bench/results.jsonl"))

# (question, substring every correct answer must contain). Verified against eay-core main.
QUESTIONS = [
    ("Which file and line defines the function that renders the Project Cortex Core? Answer with path:line only.",
     "cortex/core.rs:102"),
    ("Which source file registers the HTTP route /gateway/projects/:id/cortex/rebuild? Answer with the file path only.",
     "routes/mod.rs"),
    ("Which file defines encode_tool_name? Answer with the file path only.", "src/mcp.rs"),
    ("Which file defines canonical_root, the helper that strips the Windows verbatim path prefix? Answer with the file path only.",
     "workspace/mod.rs"),
    ("Which file defines record_cortex_run? Answer with the file path only.", "store/usage.rs"),
    ("Which file parses the x-eay-cortex request header? Answer with the file path only.", "routes/inference.rs"),
]


def last_run_id():
    with sqlite3.connect(DB) as c:
        row = c.execute("SELECT MAX(rowid) FROM cortex_runs").fetchone()
        return row[0] or 0


def runs_since(rowid):
    with sqlite3.connect(DB) as c:
        return c.execute(
            "SELECT turns, file_reads, cortex_calls FROM cortex_runs WHERE rowid > ? AND project = ? ORDER BY rowid",
            (rowid, PROJECT),
        ).fetchall()


def tokens_between(t0, t1):
    """Sum of every upstream call in this run (all tool-loop turns), requests run one at a time."""
    with sqlite3.connect(DB) as c:
        return c.execute(
            "SELECT COALESCE(SUM(input_tokens),0), COALESCE(SUM(cached_tokens),0), COUNT(*) FROM usage "
            "WHERE source = 'cortex-bench' AND project = ? AND ts >= ? AND ts <= ?",
            (PROJECT, t0, t1),
        ).fetchone()


def ask(model, question, cortex_on):
    headers = {
        "content-type": "application/json",
        "x-eay-project": PROJECT,
        "x-eay-session-id": f"bench-{uuid.uuid4().hex[:10]}",
        "x-eay-source": "cortex-bench",
    }
    if os.environ.get("EAY_GATEWAY_ADMIN_TOKEN"):
        headers["x-admin-token"] = os.environ["EAY_GATEWAY_ADMIN_TOKEN"]
    if not cortex_on:
        headers["x-eay-cortex"] = "off"
    body = json.dumps({"model": model, "stream": False, "messages": [{"role": "user", "content": question}]}).encode()
    req = urllib.request.Request(f"{GW}/v1/chat/completions", data=body, headers=headers, method="POST")
    with urllib.request.urlopen(req, timeout=600) as r:
        return json.loads(r.read())


def main():
    if not PROJECT or len(sys.argv) < 3:
        sys.exit("usage: EAY_BENCH_PROJECT=prj_... cortex_bench.py <label> <model> [repeats]")
    OUT.parent.mkdir(parents=True, exist_ok=True)
    label, model = sys.argv[1], sys.argv[2]
    repeats = int(sys.argv[3]) if len(sys.argv) > 3 else 1
    for _ in range(repeats):
        for qi, (question, expected) in enumerate(QUESTIONS, 1):
            for cortex_on in (True, False):
                mark = last_run_id()
                t0 = time.time()
                try:
                    d = ask(model, question, cortex_on)
                    answer = (d["choices"][0]["message"].get("content") or "").strip()
                    used_model = d.get("model")
                    err = None
                except Exception as e:  # keep going; one failed call must not lose the batch
                    answer, used_model, err = "", None, str(e)[:200]
                inp, cached, calls_upstream = tokens_between(t0 - 0.5, time.time() + 0.5)
                runs = runs_since(mark)
                turns, reads, calls = (runs[-1] if runs else (None, None, None))
                # prompt_tokens of the final turn only; total input comes from the usage table.
                row = {
                    "label": label, "model": model, "used_model": used_model, "q": qi,
                    "cortex": cortex_on, "correct": expected in answer, "answer": answer[:120],
                    "turns": turns, "file_reads": reads, "cortex_calls": calls,
                    "input_tokens": inp, "cached_tokens": cached, "upstream_calls": calls_upstream,
                    "secs": round(time.time() - t0, 1), "error": err,
                }
                with OUT.open("a") as f:
                    f.write(json.dumps(row) + "\n")
                print(json.dumps(row), flush=True)


if __name__ == "__main__":
    main()
