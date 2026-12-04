# Contributing to `remcards`

Every change in `remcards` is evaluated against one north star: **measurably drop AI token/context usage while preserving or improving task quality, with sub-5ms core routing latency and zero external dependencies.**

## Local Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
cargo test --release --test eval_benchmarks -- --nocapture
```

## Architecture Map

- `src/deck/` — `.remcards.deck` parser, deterministic `BTreeMap` writer, BPE-calibrated token estimator, 3-tier deck layering (`Global < Repo < Local`).
- `src/hydrate/` — Pure-Rust multi-language structural symbol extractor (`symbols.rs`), subproject-first caller finder (`callers.rs`), and two-pass zero-read cold-start micro-map (`cold_map.rs`).
- `src/anchor/` — CRLF-normalized SHA-256 whole-file & live-symbol-span drift verification.
- `src/distill/` — Lossless-signal command output distillers (Cargo, JS/TS, Pytest, Go, Git, Generic).
- `src/router/` — High-signal-gated BM25+ lexical scorer, multi-signal trigger fusion, relative margin pruning, and exact 0-1 DP token-budget knapsack.
- `src/import/` — Deterministic `CLAUDE.md` / `AGENTS.md` / `GEMINI.md` splitter, path/symbol resolver, and `!`/`X`/`>` compressor.
- `src/scanner/` — Zero-LLM cold-start repo analyzer (Rust, Node/TS, MSBuild, Python, Go, PowerShell/Make/Just, GitHub Actions).
- `src/state/` — Out-of-tree session dedup, read ledger, compaction recovery (`working_set.json`), active-workspace MCP bridge, and local ROI ledger (`metrics.jsonl`).
- `src/adapters/` — Shared `HarnessAdapter` trait + Antigravity, Claude Code, Gemini CLI, and Codex CLI implementations.
- `src/mcp/` — Pure synchronous JSON-RPC 2.0 stdio server (`rem_recall`, `rem_save`, `rem_run`; standing schema strictly `< 240` tokens).

## Adding a New Harness Adapter

1. Implement `HarnessAdapter` in `src/adapters/<tool>.rs`.
2. Map the harness's hook payloads into normalized `HookEvent` variants and format `HookOutcome` back to its native JSON contract.
3. Make `install()` **non-destructive and idempotent** (merge into existing JSON/TOML configs using `upsert_hook_group` / `upsert_mcp_server_json`, and use `stage_global_binary` on `--global`).
4. Add a unit test verifying idempotent merging plus a hook round-trip assertion in `tests/eval_benchmarks.rs`.

## Licensing

Contributions are licensed under the [MIT License](LICENSE).
