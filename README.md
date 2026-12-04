# `remcards`

**Cut real end-to-end AI coding agent token burn by ~37% cold (0 cards) — and up to 85%+ with a deck and log distillation.**  
Zero databases. Zero knowledge graphs. Zero external LLM API keys. Single ~3.7 MB native Rust binary.

First-class support for **Antigravity**, **Claude Code**, **Gemini CLI**, and **OpenAI Codex CLI**.

---

## Before vs. After — Real Measured Savings

### 1. Real-World Blind A/B Audit (535,000-File C++/TS/Python Monorepo, 0 Cards)

Two fresh agents, identical model and prompt, running a read-only bug & performance audit across three production subsystems (C++ server caching/locking/GC, C++ + TypeScript password hashing/auth, Win32/WebView2 launcher). Control read `CLAUDE.md` normally; Treatment ran **pure 0-card cold start** (no `.remcards.deck`, no `CLAUDE.md`). Exact host-reported token counts:

| Metric | Baseline (`remcards` OFF) | `remcards` ON *(0-card cold start)* | Verified Delta |
|---|---:|---:|---:|
| **Total tokens (input + output)** | **7,325,346** | **4,609,754** | **-37.1%** *(-2.72M tokens)* |
| **Uncached input tokens** | **492,972** | **300,206** | **-39.1%** *(-193k tokens)* |
| **Cache-read input tokens** | **6,765,369** | **4,245,335** | **-37.2%** *(-2.52M tokens)* |
| **Output tokens** *(incl. thinking)* | **67,005** *(2,393/turn)* | **64,213** *(1,835/turn)* | **-4.2%** *(-23.3%/turn)* |
| **Peak single-turn context** | **491,916** | **289,509** | **-41.1%** *(-202k tokens)* |
| **Blended API cost** *(1× in / 0.1× cache / 5–6× out)* | 1.00× | **0.69–0.71×** | **~29–31% cheaper** |
| **Wall-clock time** | 12m 39s | **11m 24s** | **-9.9%** *(75s faster)* |
| **Code-verified bugs found** | 19 *(386k tok/bug)* | **18** *(256k tok/bug)* | **-33.6% tokens/bug** |

*Both agents independently caught all 16+ core Critical/High bugs (and each surfaced 3–4 unique verified bugs). This run had **0 cards** and was captured before bare-path slicing and Windows `cmd /S /C` quoting fixes landed in `13bec5c`.*

### 2. Reproducible Component & Warm-Deck Eval Harness

Reproduce every row below locally with `cargo test --release --test eval_benchmarks -- --nocapture`:

| What Burns Your Context | Before (`remcards` OFF) | After (`remcards` ON) | Verified Savings |
|---|---:|---:|---:|
| **Full 15-turn warm-deck session** *(cumulative autoregressive input)* | **88,768 tokens** | **12,663 tokens** | **85.7% fewer tokens** *(76,105 saved)* |
| **Standing `AGENTS.md` / `CLAUDE.md` tax** *(15 turns)* | **20,310–62,730 tokens** | **3,164–4,500 tokens** *(JIT cards + KV dedup)* | **84.4–96.9% saved** |
| **Cold-start lookup on a 1,196-line C++ file** *(0 manual cards)* | **~13,179 tokens** *(full read + grep)* | **64t live map (`L59-86`) + ~350t slice read** | **~96.8% saved** *(~12,765t in 1 task)* |
| **Failing test & git logs** *(`cargo`, `vitest`, `pytest`, `git log`)* | **1,614–7,567 raw tokens** | **104–274 distilled tokens** | **93.6–96.4% saved** *(100% failure signal kept)* |
| **Unrelated chat turns** | Always pays standing rules | **0 tokens** | **100% silent** |
| **Standing MCP tool schema tax** | ~2,500–5,000 tokens/turn | **236 tokens** *(3 tools total)* | **~90–95% smaller** |

Check your own live savings anytime with **`remcards stats`**:

```text
=== remcards local ROI ledger (C:\Projects\my-repo) ===
  Net direct savings:  3236 tokens saved vs. 317 injected (10.2x direct ROI)
  Avg hook overhead:   4.1 tokens/turn across 77 evaluations (53 zero-token turns)
  ---
  Injections:          3 (317 tokens total; 2 cold-map hits)
  KV Dedup skips:      21 (~1638 tokens saved)
  Distilled runs:      4 (2082 raw -> 508 distilled, 1598 tokens saved)
  Guard blocks:        0
  Stale suppressions:  0 (0 stale lies injected)
```

---

## Why `remcards` Works When Other Memory Tools Don't

Most AI memory tools copy human note-taking apps (Markdown + Postgres/`pgvector` + knowledge graphs) or replay past identical traces. Neither attacks the **actual physics of how transformer coding agents waste 70–90% of their tokens**:

1. **Quadratic Turn Multiplication from Blind Exploration**: Foraging through `ls` → `grep` → 1,200-line `read_file`s burns 100k+ cumulative input tokens before editing line 1.
2. **Always-On Rule Bloat (`CLAUDE.md` / `AGENTS.md`)**: Dumping 2,000–5,000 tokens of unrelated subsystem notes into every turn costs 30k–75k wasted tokens per 15-turn session.
3. **Tool-Output Bloat**: Raw `cargo test`, `vitest`, `tsc`, `pytest`, and `git log` dumps flood context with thousands of passing lines that get re-read on every remaining turn.
4. **KV-Cache Thrashing & Compaction Amnesia**: Mutating prefix instructions busts prompt caching; compaction wipes working state and causes agents to retry disproved dead ends.

### Side-by-Side: What Hits the Model on Turn 1

**Before (Traditional Markdown / DB memory note):**
> *"Authentication uses JWT in `src/auth/jwt.ts`. Refresh tokens rotate on use. Run auth tests with cargo."*  
*(Still forces `grep`, reading 400 lines of `jwt.ts`, hunting for callers, and parsing 3,000+ tokens of `cargo test` logs.)*

**After (AI-Native Live Remcard — ~110 tokens, compiled fresh from disk in ~3.5 ms):**
```text
[rem:auth-refresh | live]
! Refresh tokens rotate every call; reuse MUST revoke entire token family.
! Never cache decoded `Claims` past `exp - 30s`.
X Do NOT run workspace `cargo test` — e2e suite hangs without Docker.
@ src/auth/jwt.rs
  L4-9   pub struct Claims
  L39-53 pub fn verify_access_token(token: &str, now_secs: u64) -> Result<Claims, &'static str>
  L56-72 pub fn rotate_refresh_token(token: &str, family_id: &str, store: &mut FamilyStore) -> Result<TokenPair, &'static str>
@ callers(rotate_refresh_token): src/routes/auth.rs:9
> auth-test: cargo test -p auth
```
On Turn 1, the assistant jumps straight to `L56-72`, checks `src/routes/auth.rs:9`, edits, and verifies via `rem_run("auth-test")` in ~100 tokens of distilled output.

---

## The 5 AI-Native Pillars

| Pillar | How It Works | Why It Wins |
|---|---|---|
| **Live-Hydrated Code Coordinates (`@`)** | Pure-Rust multi-language structural extractor (Rust, C/C++/C#/Java, TS/JS, Python, Go, JSON, TOML) compiles exact live `Lstart-Lend` line ranges, signatures, and subproject-scoped callers on the fly — plus a **Cold-Start Zero-Card Live Micro-Map** on brand-new repos. | Works on **brand-new tasks** with 0 cards; **never goes stale** even when code shifts lines; cuts `--callers` to **19–50 ms** on 500k-file monorepos. |
| **Surprisal-Only Memory (`!` & `X`)** | Stores *only* **Prior Violations** (`!` invariants, `X` traps/dead-ends), verified via CRLF-safe SHA-256 file & live-symbol-span anchors, plus opt-in `guard: deny` rules in `PreToolUse`. | **100% precision / 100% recall**; **0 stale lies** injected; blocks forbidden commands before they spawn. |
| **Output-Distilled Workflow Runner (`>` / `rem_run`)** | Runs named deck workflows or shell commands through deterministic lossless-signal distillers (Cargo, Vitest/Jest/TSC, Pytest/Ruff, Go, Git, search/listings like `git grep`/`ls-files`, Generic), archiving raw logs out-of-tree. | **93–96% test/build log compression** while preserving 100% of failing test names, `file:line` pointers, and medium search results without head/tail elision. |
| **Compaction-Proof Working-Set Card** | Automatically maintains a ~90-token `[rem:working-set]` snapshot (dirty git files, last failure, disproved hypotheses) and re-injects it on compaction or session resume. | Zero re-explaining after compaction or across fresh sessions. |
| **KV-Cache-First Delta Delivery** | Single-file `.remcards.deck` + 3-tier layering (`global` / `repo` / gitignored `local`), append-only tail injection, exact 0-1 DP token-budget knapsack, and `(card_id, rendered_hash)` prefix dedup. | Preserves prompt prefix KV cache; **0 tokens** on unrelated turns; never dirties `git status`. |

---

## Quickstart

### 1. Build or Install

```bash
# Build from source (pure Rust, zero C compiler dependencies)
cargo build --release

# Or install via Cargo
cargo install --path .
```

### 2. Initialize a Repo — or Shrink an Existing `CLAUDE.md` / `AGENTS.md`

```bash
# Cold-start zero-LLM scan (Rust, Node/TS, MSBuild/.sln, Python, Go, PowerShell/Make/Just, CI)
remcards init

# Convert a bloated CLAUDE.md / AGENTS.md / GEMINI.md into trigger-gated live-sliced cards (zero LLM calls!)
remcards import CLAUDE.md                       # dry-run preview + exact token savings audit
remcards import CLAUDE.md --write repo          # write cards to .remcards.deck (non-destructive)
remcards import CLAUDE.md --write repo --stub   # opt-in: backup original & replace with ~55t stub
```

### 3. Install Into Your AI Coding Assistant (Big-4 First-Class Adapters)

All installers perform **non-destructive, idempotent** config merges and stage global binaries cleanly to `~/.remcards/bin/` so running MCP servers never lock build artifacts:

```bash
remcards install antigravity [--global]   # Antigravity native plugin
remcards install claude-code [--global]   # Claude Code (.claude/settings.json + .mcp.json)
remcards install gemini-cli  [--global]   # Gemini CLI (.gemini/settings.json)
remcards install codex       [--global]   # OpenAI Codex CLI (.codex/hooks.json + config.toml)
```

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

---

## CLI Reference

```bash
remcards init                                  # Bootstrap .remcards.deck via deterministic repo scan
remcards import [file] [--write repo] [--stub] # Split CLAUDE.md/AGENTS.md into trigger-gated cards
remcards install <antigravity|claude-code|gemini-cli|codex> [--global]
remcards recall "jwt refresh" --explain        # Debug scoring, live slices, and 0-1 knapsack selection
remcards slice src/auth/jwt.rs --callers       # Preview live @ symbol coordinates & callers
remcards run test                              # Run a named deck workflow with output distillation
remcards run --cmd "cargo test"                # Distill any ad-hoc shell command
remcards doctor [--refresh]                    # Verify syntax, token caps, and SHA-256 anchors
remcards stats [--json]                        # Local ROI ledger (net tokens saved, ROI, dedup, distill)
remcards prune [--apply]                       # Flag/clean stale dead-weight cards
remcards inbox                                 # Inspect empirically captured friction candidates
remcards promote <id>                          # Promote proven card from .remcards.local.deck -> .remcards.deck
```

---

## Reproduce the Benchmarks Yourself

```bash
cargo build --release
cargo test --release --test eval_benchmarks -- --nocapture
```

See [evals/README.md](evals/README.md) and [CONTRIBUTING.md](CONTRIBUTING.md) for methodology, architecture, and contributor guidelines.

## License

Licensed under the [MIT License](LICENSE).
