#!/usr/bin/env python3
"""
Opt-in billed end-to-end A/B benchmark harness for remcards (tokbench-style).

Runs an identical real coding task across two isolated worktrees/copies:
  - Arm A (baseline): repo as-is (including any existing CLAUDE.md), NO remcards.
  - Arm B (remcards): repo with remcards installed, either:
      * mode=warm (default): runs `remcards init` + `remcards import CLAUDE.md --write repo --stub` (if CLAUDE.md exists)
      * mode=cold: 0-card cold start with hooks + MCP + auto PreToolUse Bash distillation

Captures exact API-billed token usage (`input_tokens`, `cache_read_input_tokens`,
`cache_creation_input_tokens`, `output_tokens`, `total_cost_usd`), wall-clock time,
and objective task pass/fail via `--verify-cmd` across `--runs N` repetitions.

Requires `claude` CLI (Claude Code headless `-p --output-format stream-json --verbose`)
and `remcards` on PATH (or `--remcards-bin`). Never runs in CI.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any


def parse_claude_stream_json(raw_stdout: str) -> dict[str, Any]:
    """Extract exact billed token usage and turn count from Claude Code stream-json output."""
    turns = []
    final_result: dict[str, Any] = {}
    for line in raw_stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        msg_type = obj.get("type")
        if msg_type == "assistant":
            usage = (obj.get("message") or {}).get("usage") or {}
            if usage:
                turns.append(
                    {
                        "turn": len(turns) + 1,
                        "input_tokens": int(usage.get("input_tokens") or 0),
                        "cache_read_tokens": int(usage.get("cache_read_input_tokens") or 0),
                        "cache_creation_tokens": int(usage.get("cache_creation_input_tokens") or 0),
                        "output_tokens": int(usage.get("output_tokens") or 0),
                    }
                )
        elif msg_type == "result":
            final_result = obj

    usage_agg = final_result.get("usage") or {}
    if usage_agg:
        in_tok = int(usage_agg.get("input_tokens") or 0)
        cache_read = int(usage_agg.get("cache_read_input_tokens") or 0)
        cache_create = int(usage_agg.get("cache_creation_input_tokens") or 0)
        out_tok = int(usage_agg.get("output_tokens") or 0)
    else:
        in_tok = sum(t["input_tokens"] for t in turns)
        cache_read = sum(t["cache_read_tokens"] for t in turns)
        cache_create = sum(t["cache_creation_tokens"] for t in turns)
        out_tok = sum(t["output_tokens"] for t in turns)

    total_in = in_tok + cache_read + cache_create
    peak_ctx = max(
        (t["input_tokens"] + t["cache_read_tokens"] + t["cache_creation_tokens"] for t in turns),
        default=total_in,
    )
    cost_usd = final_result.get("total_cost_usd")
    return {
        "turns": len(turns) or int(final_result.get("num_turns") or 0),
        "uncached_input_tokens": in_tok,
        "cache_read_tokens": cache_read,
        "cache_creation_tokens": cache_create,
        "total_input_tokens": total_in,
        "output_tokens": out_tok,
        "total_tokens": total_in + out_tok,
        "peak_turn_context_tokens": peak_ctx,
        "reported_cost_usd": float(cost_usd) if cost_usd is not None else None,
        "blended_cost_eq_1_0.1_5": round(in_tok + 1.25 * cache_create + 0.1 * cache_read + 5.0 * out_tok, 1),
        "turn_breakdown": turns,
    }


def copy_repo(src: Path, dst: Path) -> None:
    def ignore_junk(_dir: str, names: list[str]) -> set[str]:
        return {n for n in names if n in {"target", "node_modules", ".venv", "__pycache__"}}

    shutil.copytree(src, dst, ignore=ignore_junk)


def prepare_remcards_arm(repo_dir: Path, remcards_bin: str, mode: str) -> None:
    subprocess.run(
        [remcards_bin, "install", "claude-code"],
        cwd=repo_dir,
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if mode == "warm":
        subprocess.run(
            [remcards_bin, "init", "--no-gitignore"],
            cwd=repo_dir,
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        for doc_name in ("CLAUDE.md", "AGENTS.md"):
            doc = repo_dir / doc_name
            if doc.is_file():
                subprocess.run(
                    [remcards_bin, "import", str(doc), "--write", "repo", "--stub"],
                    cwd=repo_dir,
                    check=True,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                break


def run_arm(
    *,
    arm_name: str,
    repo_src: Path,
    prompt: str,
    verify_cmd: str | None,
    claude_bin: str,
    remcards_bin: str,
    model: str | None,
    mode: str,
    max_turns: int,
    timeout_sec: int,
) -> dict[str, Any]:
    with tempfile.TemporaryDirectory(prefix=f"remcards-bench-{arm_name}-") as tmp:
        work_repo = Path(tmp) / "repo"
        copy_repo(repo_src, work_repo)

        env = os.environ.copy()
        env["REMCARDS_HOME"] = str(Path(tmp) / "remcards_home")

        if arm_name == "remcards":
            prepare_remcards_arm(work_repo, remcards_bin, mode)
        else:
            # Ensure baseline never inherits workspace remcards hooks/mcp if present
            shutil.rmtree(work_repo / ".claude", ignore_errors=True)
            for p in (".mcp.json", ".remcards.deck", ".remcards.local.deck"):
                f = work_repo / p
                if f.exists():
                    f.unlink()

        cmd = [
            claude_bin,
            "-p",
            prompt,
            "--output-format",
            "stream-json",
            "--verbose",
            "--max-turns",
            str(max_turns),
            "--dangerously-skip-permissions",
        ]
        if model:
            cmd.extend(["--model", model])

        t0 = time.monotonic()
        proc = subprocess.run(
            cmd,
            cwd=work_repo,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout_sec,
        )
        elapsed = round(time.monotonic() - t0, 2)
        metrics = parse_claude_stream_json(proc.stdout)

        task_passed: bool | None = None
        verify_exit: int | None = None
        if verify_cmd:
            vproc = subprocess.run(
                verify_cmd,
                cwd=work_repo,
                env=env,
                shell=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=timeout_sec,
            )
            verify_exit = vproc.returncode
            task_passed = vproc.returncode == 0

        return {
            "arm": arm_name,
            "mode": mode if arm_name == "remcards" else "baseline",
            "claude_exit_code": proc.returncode,
            "elapsed_sec": elapsed,
            "task_passed": task_passed,
            "verify_exit_code": verify_exit,
            **metrics,
        }


def aggregate_runs(runs: list[dict[str, Any]]) -> dict[str, Any]:
    keys = [
        "turns",
        "elapsed_sec",
        "uncached_input_tokens",
        "cache_read_tokens",
        "cache_creation_tokens",
        "total_input_tokens",
        "output_tokens",
        "total_tokens",
        "peak_turn_context_tokens",
        "blended_cost_eq_1_0.1_5",
    ]
    agg: dict[str, Any] = {
        "n": len(runs),
        "pass_rate": (
            round(sum(1 for r in runs if r["task_passed"] is True) / len(runs), 3)
            if runs and runs[0]["task_passed"] is not None
            else None
        ),
    }
    for k in keys:
        vals = [float(r[k]) for r in runs]
        agg[f"mean_{k}"] = round(statistics.mean(vals), 2)
        agg[f"median_{k}"] = round(statistics.median(vals), 2)
    costs = [r["reported_cost_usd"] for r in runs if r["reported_cost_usd"] is not None]
    if costs:
        agg["mean_reported_cost_usd"] = round(statistics.mean(costs), 5)
    return agg


def main() -> int:
    ap = argparse.ArgumentParser(description="Opt-in billed end-to-end A/B eval harness for remcards.")
    ap.add_argument("--repo", required=True, type=Path, help="Path to target git repository")
    ap.add_argument("--prompt", required=True, help="Task prompt given identically to both arms")
    ap.add_argument("--verify-cmd", default=None, help="Objective pass/fail check command run after agent exits")
    ap.add_argument("--runs", type=int, default=3, help="Number of paired A/B runs (default: 3)")
    ap.add_argument("--mode", choices=["warm", "cold"], default="warm", help="remcards setup mode (warm imports CLAUDE.md + init; cold uses 0 cards)")
    ap.add_argument("--model", default=None, help="Optional Claude model override")
    ap.add_argument("--claude-bin", default="claude", help="Path to claude CLI binary")
    ap.add_argument("--remcards-bin", default="remcards", help="Path to remcards binary")
    ap.add_argument("--max-turns", type=int, default=30, help="Max turns per run")
    ap.add_argument("--timeout", type=int, default=600, help="Per-run timeout in seconds")
    ap.add_argument("--out", type=Path, default=Path("live_bench_results.json"), help="Output anonymized JSON path")
    args = ap.parse_args()

    if not args.repo.is_dir():
        print(f"error: repo directory not found: {args.repo}", file=sys.stderr)
        return 2

    baseline_runs = []
    remcards_runs = []
    for i in range(1, args.runs + 1):
        print(f"[{i}/{args.runs}] Running baseline arm...", flush=True)
        b = run_arm(
            arm_name="baseline",
            repo_src=args.repo,
            prompt=args.prompt,
            verify_cmd=args.verify_cmd,
            claude_bin=args.claude_bin,
            remcards_bin=args.remcards_bin,
            model=args.model,
            mode=args.mode,
            max_turns=args.max_turns,
            timeout_sec=args.timeout,
        )
        baseline_runs.append(b)
        print(
            f"  baseline: {b['total_tokens']:,} tok (in={b['uncached_input_tokens']:,} cache={b['cache_read_tokens']:,} out={b['output_tokens']:,}) pass={b['task_passed']} ({b['elapsed_sec']}s)",
            flush=True,
        )

        print(f"[{i}/{args.runs}] Running remcards ({args.mode}) arm...", flush=True)
        r = run_arm(
            arm_name="remcards",
            repo_src=args.repo,
            prompt=args.prompt,
            verify_cmd=args.verify_cmd,
            claude_bin=args.claude_bin,
            remcards_bin=args.remcards_bin,
            model=args.model,
            mode=args.mode,
            max_turns=args.max_turns,
            timeout_sec=args.timeout,
        )
        remcards_runs.append(r)
        print(
            f"  remcards: {r['total_tokens']:,} tok (in={r['uncached_input_tokens']:,} cache={r['cache_read_tokens']:,} out={r['output_tokens']:,}) pass={r['task_passed']} ({r['elapsed_sec']}s)",
            flush=True,
        )

    agg_b = aggregate_runs(baseline_runs)
    agg_r = aggregate_runs(remcards_runs)

    def pct_delta(base_v: float, treat_v: float) -> float:
        return round((treat_v - base_v) * 100.0 / base_v, 2) if base_v else 0.0

    report = {
        "mode": args.mode,
        "runs_per_arm": args.runs,
        "model": args.model or "default",
        "verify_cmd_configured": args.verify_cmd is not None,
        "summary": {
            "baseline": agg_b,
            "remcards": agg_r,
            "delta_pct": {
                "mean_total_tokens_pct": pct_delta(agg_b["mean_total_tokens"], agg_r["mean_total_tokens"]),
                "mean_uncached_input_pct": pct_delta(agg_b["mean_uncached_input_tokens"], agg_r["mean_uncached_input_tokens"]),
                "mean_cache_read_pct": pct_delta(agg_b["mean_cache_read_tokens"], agg_r["mean_cache_read_tokens"]),
                "mean_output_tokens_pct": pct_delta(agg_b["mean_output_tokens"], agg_r["mean_output_tokens"]),
                "mean_peak_context_pct": pct_delta(agg_b["mean_peak_turn_context_tokens"], agg_r["mean_peak_turn_context_tokens"]),
                "mean_blended_cost_eq_pct": pct_delta(agg_b["mean_blended_cost_eq_1_0.1_5"], agg_r["mean_blended_cost_eq_1_0.1_5"]),
                "mean_elapsed_sec_pct": pct_delta(agg_b["mean_elapsed_sec"], agg_r["mean_elapsed_sec"]),
            },
        },
        "runs": {
            "baseline": baseline_runs,
            "remcards": remcards_runs,
        },
    }

    args.out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"\nWrote live benchmark report to {args.out}")
    print(json.dumps(report["summary"]["delta_pct"], indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
