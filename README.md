# `remcards`

**An AI-native context efficiency engine for coding assistants.**  
Zero databases. Zero knowledge graphs. Zero external LLM API keys. Single ~3.7 MB native Rust binary.

Works out of the box with **Antigravity**, **Claude Code**, **Gemini CLI**, and **OpenAI Codex CLI**.

---

## Why `remcards`?

Most AI memory tools still copy human note-taking apps (Markdown + Postgres/`pgvector` + graphs) or brittle past-trace replayers. Neither attacks the **actual physics of how transformer coding agents burn 70–90% of their tokens**:

1. **Quadratic Turn Multiplication from Blind Exploration**: Foraging through `ls` → `grep` → 1,200-line `read_file`s burns 100k+ cumulative input tokens before editing line 1.
2. **Bloated Static Instruction Files (`CLAUDE.md` / `AGENTS.md`)**: Dumping 2,000–5,000 tokens of unrelated subsystem notes into every single turn costs 30k–75k wasted tokens per 15-turn session.
3. **Tool-Output Bloat**: Raw `cargo test`, `vitest`, `tsc`, `pytest`, and `git log` outputs dump 3,000–20,000 tokens of passing noise into context on every check.
4. **KV-Cache Thrashing & Compaction Amnesia**: Mutating prefix instructions busts prompt caching; context compaction wipes working state and causes agents to retry disproved dead ends.

### The 5 AI-Native Pillars

| Pillar | What `remcards` Does | Measured Impact |
|---|---|---|
| **Live-Hydrated Code Coordinates (`@`)** | Pure-Rust multi-language structural extractor (Rust, C/C++/C#/Java, TS/JS, Python, Go, JSON, TOML) compiles exact live `Lstart-Lend` line ranges, signatures, and subproject-scoped callers on the fly — plus a **Cold-Start Zero-Card Live Micro-Map** on brand-new repos. | Collapses 1,196-line file foraging (~13k tokens) into a **64-token** line-pinned coordinate map on Turn 1; **never goes stale**. |
| **Surprisal-Only Memory (`!` & `X`)** | Stores *only* **Prior Violations** (`!` invariants, `X` traps/dead-ends), captured empirically from failed commands & user corrections, verified via CRLF-safe SHA-256 file & symbol anchors, plus opt-in `guard: deny` rules in `PreToolUse`. | **100% precision / 100% recall**; **0 stale lies** injected; blocks known-bad commands in milliseconds before they spawn. |
| **Output-Distilled Workflow Runner (`>` / `rem_run`)** | Runs named deck workflows or shell commands through deterministic lossless-signal distillers (Cargo, Vitest/Jest/TSC, Pytest/Ruff, Go, Git, Generic), archiving raw logs out-of-tree. | **93–96% log token compression** while preserving 100% of failing test names, `file:line` pointers, and assertions. |
| **Compaction-Proof Working-Set Card** | Automatically maintains a ~90-token `[rem:working-set]` snapshot (dirty git files, last failure, disproved hypotheses) and re-injects it on compaction or session resume. | Zero re-explaining after compaction or across fresh sessions. |
| **KV-Cache-First Delta Delivery** | Single-file `.remcards.deck` + 3-tier layering (`global` / `repo` / gitignored `local`), append-only tail injection, exact 0-1 DP token-budget knapsack, and `(card_id, rendered_hash)` prefix dedup. | **85.7% total multi-turn token reduction**; **0 tokens** on unrelated turns; **236-token** total 3-tool MCP schema. |

---

## Quickstart

### 1. Build or Install

```bash
# Build from source (pure Rust, zero C compiler dependencies)
cargo build --release

# Or install via Cargo
cargo install --path .
```

### 2. Initialize a Repository (or Migrate an Existing `CLAUDE.md` / `AGENTS.md`)

```bash
# Cold-start zero-LLM scan (Rust, Node/TS, MSBuild/.sln, Python, Go, PowerShell/Make/Just, CI)
remcards init

# Or convert an existing bloated CLAUDE.md / AGENTS.md / GEMINI.md into trigger-gated live cards!
remcards import CLAUDE.md                  # dry-run preview + savings audit
remcards import CLAUDE.md --write repo     # write cards to .remcards.deck (non-destructive)
remcards import CLAUDE.md --write repo --stub  # opt-in: backup original & replace with ~55t stub
```

### 3. Install Into Your AI Coding Assistant (Big-4 First-Class Adapters)

All installers perform **non-destructive, idempotent** config merges and stage global installs cleanly into `~/.remcards/bin/` so running MCP servers never lock build artifacts:

```bash
# Antigravity (native plugin: .agents/plugins/remcards/ or ~/.gemini/config/plugins/remcards/)
remcards install antigravity [--global]

# Claude Code (.claude/settings.json + .mcp.json, or ~/.claude/settings.json + ~/.claude.json)
remcards install claude-code [--global]

# Gemini CLI (.gemini/settings.json or ~/.gemini/settings.json — hooks + mcpServers)
remcards install gemini-cli [--global]

# OpenAI Codex CLI (.codex/hooks.json + .codex/config.toml, or ~/.codex/...)
remcards install codex [--global]
```

Every assistant gets:
- **Synchronous lifecycle hooks** (sub-5ms in-process route+hydrate, 0-token silence on unmatched turns, active-workspace MCP bridge)
- **3 ultra-compact stdio MCP tools** (`rem_recall`, `rem_save`, `rem_run` — **236 tokens** combined standing schema)

---

## `.remcards.deck` Format

Single human-readable, deterministically ID-sorted file per tier:

```text
# remcards deck v1
budget.turn = 300
budget.session = 1500

@card auth-refresh [subsystem]
when: paths="src/auth/**" | err="TokenExpiredError|ERR_JWT_REUSE" | ask="auth,jwt,refresh,token"
anchor: src/auth/jwt.rs::rotate_refresh_token#sha256:3d4e5f6a7b8c
slice: src/auth/jwt.rs :: Claims, verify_access_token, rotate_refresh_token +callers
guard: deny cmd="^(npm|yarn)\b" "Use pnpm instead of npm/yarn."
priority: high
---
! Refresh tokens rotate every call; reuse MUST revoke entire token family.
! Never cache decoded `Claims` past `exp - 30s`.
X Do NOT run workspace `cargo test` — e2e suite hangs without Docker.
> auth-test: cargo test -p auth
```

**Live-hydrated payload injected into context (~110 tokens — zero metadata overhead):**

```text
[rem:auth-refresh | live]
! Refresh tokens rotate every call; reuse MUST revoke entire token family.
! Never cache decoded `Claims` past `exp - 30s`.
X Do NOT run workspace `cargo test` — e2e suite hangs without Docker.
@ src/auth/jwt.rs
  L4-9   pub struct Claims
  L38-51 pub fn verify_access_token(token: &str, now_secs: u64) -> Result<Claims, &'static str>
  L56-72 pub fn rotate_refresh_token(token: &str, family_id: &str, store: &mut FamilyStore) -> Result<TokenPair, &'static str>
@ callers(rotate_refresh_token): src/routes/auth.rs:9
> auth-test: cargo test -p auth
```

---

## CLI Reference

```bash
remcards init                               # Bootstrap .remcards.deck via deterministic repo scan
remcards import [file] [--write repo] [--stub] # Split CLAUDE.md/AGENTS.md into trigger-gated cards
remcards install <antigravity|claude-code|gemini-cli|codex> [--global]
remcards recall "jwt refresh" --explain     # Debug scoring, live slices, and 0-1 knapsack selection
remcards slice src/auth/jwt.rs --callers    # Preview live @ symbol coordinates & callers
remcards run test                           # Run a named deck workflow with output distillation
remcards run --cmd "cargo test"             # Distill any ad-hoc shell command
remcards doctor [--refresh]                 # Verify syntax, token caps, and SHA-256 anchors
remcards stats [--json]                     # Local ROI ledger (tokens saved, dedup, guards, distill)
remcards prune [--apply]                    # Flag/clean stale dead-weight cards
remcards inbox                              # Inspect empirically captured friction candidates
remcards promote <id>                       # Promote proven card from .remcards.local.deck -> .remcards.deck
```

---

## Reproducible Benchmarks

```bash
cargo build --release
cargo test --release --test eval_benchmarks -- --nocapture
```

| Benchmark | Measured Result |
|---|---|
| 15-Turn Transformer Economics (`eval_1`) | **84.4%** rules-only reduction vs `AGENTS.md`; **85.7%** full-session cumulative reduction (`88,768 → 12,663` tokens); **0t** on unrelated turns |
| Output Distillation (`eval_3`) | Cargo **94.9%**, Vitest **96.4%**, Pytest **93.6%** token compression (100% failure signal retained) |
| Routing Accuracy (`eval_4`) | **100.0% Precision / 100.0% Recall**, exact 0-1 DP knapsack |
| Core Latency (`eval_7`) | In-process route + live hydrate **P50 = 2.54 ms / P99 = 3.96 ms**; MCP standing schema **236 tokens** |
| Real 535k-File C++/TS/Python Monorepo | Cold-start live map pinpoints exact symbols inside 1,196-line C++ files in **64 tokens**; subproject-scoped `--callers` in **19–50 ms**; `git log --stat` distilled **7,567 → 274 tokens (96.4%)** |

See [evals/README.md](evals/README.md) and [CONTRIBUTING.md](CONTRIBUTING.md) for details.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
