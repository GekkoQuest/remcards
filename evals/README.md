# `remcards` Benchmarks & Evaluation Suite

`remcards` ships **three layers of verification** so claims stay transparent and auditable:

1. **Published Real-World Blind A/B Dataset** ([`evals/ab_monorepo_cold_start/`](./ab_monorepo_cold_start/)):
   - Exact anonymized turn-by-turn host-reported token counts ([`usage.json`](./ab_monorepo_cold_start/usage.json)) and full methodology/caveats ([`protocol.md`](./ab_monorepo_cold_start/protocol.md)) from a real 3-subsystem bug & performance audit on a 535,000-file C++/TypeScript/Python monorepo (**-37.1% total tokens**, **-41.1% peak context**, **~29–31% blended API cost**, **-9.9% wall-clock time**, 18 vs 19 verified bugs — in 0-card cold start).
2. **Opt-In Billed Live A/B Harness (`evals/live_bench.py`)**:
   - Modeled on the `tokbench` bar: runs any real repo + prompt across isolated Baseline vs. `remcards` (`warm` imported deck or `cold` 0-card) arms via `claude -p --output-format stream-json`, tracking exact API-billed `input_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`, `output_tokens`, `total_cost_usd`, wall-clock time, and objective `--verify-cmd` pass/fail across `--runs N` repetitions.
   - Example:
     ```bash
     python evals/live_bench.py \
       --repo /path/to/your-repo \
       --prompt "Fix the failing refresh-token test in src/auth/" \
       --verify-cmd "cargo test -p auth" \
       --mode warm \
       --runs 3 \
       --out results.json
     ```
3. **Deterministic Zero-API-Key CI Eval Suite (`tests/eval_benchmarks.rs`)**:
   - Runs locally and in GitHub Actions in <1 second with zero API keys to prevent regressions across all 8 engineering invariants:
     1. **`eval_1`** — Cumulative 15-turn transformer token economics on `evals/fixtures/acme_app/` (`>= 75%` reduction; currently `85.7%`, `88,768 -> 12,663t`).
     2. **`eval_2`** — Cold-start 0-card live micro-map (`<= 140t` on technical prompt; `0t` on unrelated chat).
     3. **`eval_3`** — Lossless-signal output distillation for Cargo, Vitest/TS, and Pytest (`>= 80%` compression; currently `93.6–96.4%`).
     4. **`eval_4`** — Routing precision/recall (`>= 90%`; currently `100%`) and exact 0-1 DP knapsack optimality over greedy.
     5. **`eval_5`** — Live coordinate shift immunity (`L+25`) and `100%` stale-lie suppression on drifted symbol spans.
     6. **`eval_6`** — Compaction recovery (`[rem:working-set | compacted]`) and `guard: deny` trust boundary (`Repo`/`Global` only).
     7. **`eval_7`** — Full JSON-RPC 2.0 MCP protocol (`< 240t` standing schema; currently `236t`) and hook P50/P99 latency (`< 5ms` in-process).
     8. **`eval_8`** — `remcards import` and Big-4 non-destructive adapter installs (`antigravity`, `claude-code`, `gemini-cli`, `codex`).

## Running the Deterministic Suite

```bash
cargo build --release
cargo test --release --test eval_benchmarks -- --nocapture
```
