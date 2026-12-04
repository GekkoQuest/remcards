# `remcards` Deterministic Evaluation & Transformer-Economics Benchmarks

`remcards` exists to **measurably drop token usage while maintaining or improving task execution quality in every situation**. This suite provides reproducible, zero-API-key benchmarks verifying every claim in the architecture.

## What Is Measured (`tests/eval_benchmarks.rs`)

1. **Cumulative Multi-Turn Transformer Economics (`eval_1`)**
   - Compares a realistic 15-turn coding session on `evals/fixtures/acme_app/` under:
     - **Baseline**: always-on `AGENTS.md` + full-file foraging reads + raw test failure logs.
     - **`remcards`**: JIT live-hydrated `@` coordinates + targeted symbol line-range reads + `!`/`X` surprisal invariants + KV-cache tail delta deduplication + `rem_run` output distillation.
   - Measures **both** single-injection token overhead and **cumulative autoregressive input tokens** (accounting for prefix persistence across turns).
   - Asserts `>= 75%` total token reduction, `100%` delivery of required facts & live line numbers, and `0` tokens injected on unrelated turns.

2. **Cold-Start Zero-Card Live Micro-Map (`eval_2`)**
   - Runs against a repo with **zero `.remcards.deck` cards**.
   - Asserts a technical prompt synthesizes a `<= 140`-token `[rem:live-map]` citing exact file + symbol line ranges, while an unrelated chat prompt injects **0 tokens**.

3. **Output Distillation Compression (`eval_3`)**
   - Benchmarks deterministic Cargo/Rust, Vitest/TypeScript, and Pytest failure distillers.
   - Asserts `>= 80%` token compression while preserving `100%` of failing test names, `file:line` pointers, and assertion diffs.

4. **Routing Precision/Recall & Exact 0-1 Knapsack Optimality (`eval_4`)**
   - Evaluates a 12-case labeled query set across prompt, path, command, error, and negative/unrelated cases.
   - Asserts `>= 90%` precision, `>= 90%` recall, `0` false positives on unrelated prompts, and verifies 0-1 DP knapsack superiority over greedy selection.

5. **Live Coordinate Shift Immunity & 100% Stale-Lie Suppression (`eval_5`)**
   - Shifts an anchored function down 25 lines -> verifies live `@` coordinates update automatically (`L+25`) while the `::symbol` anchor stays fresh.
   - Mutates the anchored function body -> verifies `100%` suppression of stale static claims + 1-line `[rem:stale ...]` hint only when directly touching the drifted file.

6. **Compaction Recovery & Guardrail Trust Boundary (`eval_6`)**
   - Simulates full Antigravity hook lifecycle (`SessionStart` → `PreInvocation` → `PreToolUse` → `PostToolUse` → post-compaction `PreInvocation`).
   - Asserts `guard: deny` blocks forbidden commands from `Repo` deck, ignores untrusted `Local` guards, and recovers `[rem:working-set | compacted]` automatically when `initialNumSteps` drops.

7. **MCP Schema Budget & Hook Latency (`eval_7`)**
   - Verifies full JSON-RPC 2.0 MCP flow (`initialize`, `tools/list`, `rem_save`, `rem_recall`, `rem_run`), asserts standing MCP schema `< 240` tokens, and benchmarks in-process (<5ms P99) and release binary hook latency.

## Running Benchmarks

```bash
cargo build --release
cargo test --release --test eval_benchmarks -- --nocapture
```
