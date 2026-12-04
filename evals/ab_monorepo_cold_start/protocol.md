# Real-World Blind A/B Protocol — 535,000-File Monorepo (Cold Start, 0 Cards)

This directory publishes the exact protocol and anonymized turn-by-turn host-reported token usage ([usage.json](./usage.json)) behind the real-world A/B table in [README.md](../../README.md).

## Study Design

- **Target repository (anonymized):** Production ~535,000-file C++ / MSBuild + TypeScript + Python monorepo with a 12 KB (~4,182-token) root `CLAUDE.md`.
- **Execution mode:** 100% read-only; zero repository files created or modified.
- **Model:** Identical model (`gemini-4-neon-xhigh`, max reasoning effort) across both arms.
- **Isolation:** Two completely fresh, independent agent contexts launched in parallel on the exact same prompt.
- **`remcards` commit tested:** `7ed630c` (prior to bare-path slicing and Windows `cmd /S /C` quoting fixes in `13bec5c`).

## Arm Definitions & Important Caveats

1. **Control (`baseline_no_remcards`):**
   - Standard coding-assistant workflow: read the repo's `CLAUDE.md`, search via PowerShell/shell commands, read source files via `read_file`, verify findings in source.
   - Barred from calling any `remcards` MCP tool or binary.
2. **Treatment (`remcards_cold_start_0_cards`):**
   - **Pure 0-card cold start:** No `.remcards.deck` present in the repo, and **barred from reading `CLAUDE.md`** (intentional handicap to measure pure cold-start retrieval/slicing/distillation without pre-authored cards).
   - Used `rem_recall`, `rem_run`, and targeted `StartLine`/`EndLine` `read_file` calls.

### Known Limitations (Stated Explicitly)
- **Single run (`n = 1` per arm):** Because of the cost and duration (~12 min per arm) of a deep multi-subsystem audit, this initial record is a single paired run. For reproducible multi-run (`n >= 3`) billed benchmarking with matched `CLAUDE.md` vs. `remcards import CLAUDE.md --write repo --stub`, use [evals/live_bench.py](../live_bench.py).
- **Asymmetric `CLAUDE.md` access:** Control had access to the 12 KB `CLAUDE.md` architecture guide while Treatment had neither `CLAUDE.md` nor an imported `.remcards.deck` — a handicap *against* `remcards`.
- **Pre-fix friction in Treatment:** The transcript exposed 19 failed/no-match `rem_run`/`rem_recall` calls (mostly Windows `cmd /C` quote escaping and bare-path `rem_recall` misses) and 8 elided `git grep`/`ls-files` listings; all of those were fixed in commit `13bec5c`.

## Task Prompt (Anonymized Structure)

Both agents received the exact same read-only 3-subsystem audit brief:
1. **Subsystem 1 (C++ server caching, locking & GC lifecycle):** Audit lock guards, garbage-collection lifecycle, disconnect cleanup, DB transactions, and block ID allocation for missing locks, UAF hazards, memory leaks, or lock contention.
2. **Subsystem 2 (C++ server + TypeScript web password hashing & auth):** Audit password verification/rehashing, username/password validation edge cases, replay races, and CPU/event-loop bottlenecks.
3. **Subsystem 3 (Win32/WebView2 desktop launcher):** Audit embedded UI resource wiring, DPAPI session token persistence, and update/launch thread-safety or blocking UI I/O.

Deliverable required for both arms: only genuine, code-verified findings with subsystem, severity (`Critical` / `High` / `Medium` / `Low`), exact `file:line`, 1–2 sentence root cause, and 1-sentence concrete fix.

## Results Summary (from [`usage.json`](./usage.json))

| Metric | Baseline (no `remcards`) | `remcards` (0-card cold start) | Delta |
|---|---:|---:|---:|
| Wall-clock time | 759.0s (12m 39s) | **684.0s (11m 24s)** | **-9.9%** |
| Planner turns | 28 | 35 | +7 |
| Peak single-turn context | 491,916 | **289,509** | **-41.1%** |
| Uncached input tokens | 492,972 | **300,206** | **-39.1%** |
| Cache-read tokens | 6,765,369 | **4,245,335** | **-37.2%** |
| Total input tokens | 7,258,341 | **4,545,541** | **-37.4%** |
| Output tokens (incl. thinking) | 67,005 (2,393/turn) | **64,213 (1,835/turn)** | **-4.2%** (-23.3%/turn) |
| **Total tokens (in + out)** | **7,325,346** | **4,609,754** | **-37.1%** |
| Blended cost eq *(1× / 0.1× / 5×)* | 1,504,534 | **1,045,805** | **-30.5%** |
| Blended cost eq *(1× / 0.1× / 6×)* | 1,571,539 | **1,110,018** | **-29.4%** |
| Code-verified findings | 19 (3C / 10H / 5M / 1L) | 18 (3C / 9H / 5M / 1L) | -33.6% tok/finding |

## Quality Verification

- All reported findings were audited against source; both arms independently surfaced all 16+ core Critical/High bugs across the 3 subsystems.
- Each arm surfaced 3–4 genuine unique bugs missed by the other (all spot-verified in source).
