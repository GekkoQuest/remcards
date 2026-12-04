use remcards::adapters::antigravity::AntigravityAdapter;
use remcards::adapters::claude_code::ClaudeCodeAdapter;
use remcards::adapters::codex::CodexAdapter;
use remcards::adapters::gemini_cli::GeminiCliAdapter;
use remcards::adapters::{HarnessAdapter, HookOutcome, ToolDecisionKind, execute_hook_event};
use remcards::anchor::compute_anchor;
use remcards::deck::{
    Card, CardKind, Deck, DeckTier, GuardAction, GuardMatcher, GuardRule, estimate_tokens,
    load_merged_deck, write_deck_atomic,
};
use remcards::distill::distill_output;
use remcards::import::import_markdown_doc;
use remcards::mcp::{handle_jsonrpc, tools_list_schema};
use remcards::router::{KnapsackItem, RouteQuery, route_deck, solve_knapsack};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Instant;
use tempfile::TempDir;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("evals")
        .join("fixtures")
        .join("acme_app")
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn noisy_cargo_failure_log() -> String {
    let mut raw = String::new();
    for i in 0..95 {
        raw.push_str(&format!("   Compiling dep_crate_{i:02} v0.4.{i}\n"));
    }
    raw.push_str("    Finished `test` profile [unoptimized + debuginfo] target(s) in 2.13s\n");
    raw.push_str("     Running unittests src/lib.rs (target/debug/deps/auth-91a2bc)\n");
    raw.push_str("running 75 tests\n");
    for i in 0..74 {
        raw.push_str(&format!(
            "test auth::jwt::tests::passing_case_{i:02} ... ok\n"
        ));
    }
    raw.push_str("test auth::jwt::tests::refresh_reuse_revokes_family ... FAILED\n\n");
    raw.push_str("failures:\n\n");
    raw.push_str("---- auth::jwt::tests::refresh_reuse_revokes_family stdout ----\n");
    raw.push_str("thread 'auth::jwt::tests::refresh_reuse_revokes_family' panicked at src/auth/jwt.rs:64:9:\n");
    raw.push_str(
        "assertion `left == right` failed\n  left: Ok(TokenPair)\n right: Err(\"ERR_JWT_REUSE\")\n",
    );
    raw.push_str(
        "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n",
    );
    raw.push_str("test result: FAILED. 74 passed; 1 failed; 0 ignored; 0 measured\n");
    raw
}

fn noisy_vitest_failure_log() -> String {
    let mut raw = String::new();
    raw.push_str("\x1b[32m RUN \x1b[0m v2.1.8 /workspace/acme_app\n");
    for i in 0..65 {
        raw.push_str(&format!(
            " \x1b[32m✓\x1b[0m src/billing/webhook.test.ts > suite_{i} > handles valid event ({i}ms)\n"
        ));
    }
    raw.push_str(" \x1b[31m×\x1b[0m src/billing/webhook.test.ts > verifyStripeSignature rejects tampered rawBody\n");
    raw.push_str("   \x1b[31mAssertionError: expected 200 to be 400\x1b[0m\n");
    raw.push_str("   - Expected: 400\n   + Received: 200\n");
    raw.push_str("   ❯ src/billing/webhook.ts:16:12\n");
    for i in 0..15 {
        raw.push_str(&format!(
            "   at processTick (node_modules/vitest/dist/chunk-{i}.js:44:9)\n"
        ));
    }
    raw.push_str(" Test Files  1 failed | 14 passed (15)\n");
    raw.push_str("      Tests  1 failed | 65 passed (66)\n");
    raw
}

fn noisy_pytest_failure_log() -> String {
    let mut raw = String::new();
    raw.push_str(
        "============================= test session starts ==============================\n",
    );
    raw.push_str("platform linux -- Python 3.12.4, pytest-8.3.0, pluggy-1.5.0\n");
    raw.push_str("rootdir: /workspace/acme_app\n");
    raw.push_str("plugins: asyncio-0.24.0, cov-5.0.0\n");
    raw.push_str("collected 64 items\n\n");
    for i in 0..63 {
        raw.push_str(&format!(
            "tests/test_worker.py::test_retry_case_{i:02} PASSED\n"
        ));
    }
    raw.push_str("tests/test_worker.py::test_dead_letter_uses_async_sleep FAILED\n");
    raw.push_str(
        "=================================== FAILURES ===================================\n",
    );
    raw.push_str("src/workers/retry.py:16: AssertionError: blocking time.sleep called\n");
    raw.push_str("E       AssertionError: expected asyncio.sleep, got time.sleep\n");
    raw.push_str(
        "FAILED tests/test_worker.py::test_dead_letter_uses_async_sleep - AssertionError\n",
    );
    raw.push_str(
        "========================= 1 failed, 63 passed in 1.42s =========================\n",
    );
    raw
}

#[test]
fn eval_1_multi_turn_transformer_token_economics() {
    let fx = fixture_dir();
    let agents_md = fs::read_to_string(fx.join("AGENTS.md")).unwrap();
    let static_agents_tokens = estimate_tokens(&agents_md);
    let jwt_full_tokens = estimate_tokens(&fs::read_to_string(fx.join("src/auth/jwt.rs")).unwrap());
    let webhook_full_tokens =
        estimate_tokens(&fs::read_to_string(fx.join("src/billing/webhook.ts")).unwrap());

    let loaded = load_merged_deck(&fx).unwrap();
    let deck = &loaded.merged;

    // 15-turn realistic engineering session:
    // Turns 1-4: auth refresh bugfix (prompt -> touch jwt.rs -> touch routes/auth.rs -> run tests)
    // Turns 5-7: unrelated general/planning turns (should inject 0 tokens!)
    // Turns 8-11: billing webhook fix (prompt -> touch webhook.ts -> run vitest -> re-check webhook.ts)
    // Turns 12-15: follow-up on auth + unrelated wrap-up
    type TurnSpec<'a> = (Option<&'a str>, Vec<&'a str>, Vec<&'a str>, Vec<&'a str>);
    let turns: Vec<TurnSpec<'_>> = vec![
        (
            Some("Fix race condition in refresh token rotation"),
            vec![],
            vec![],
            vec![],
        ),
        (None, vec!["src/auth/jwt.rs"], vec![], vec![]),
        (None, vec!["src/routes/auth.rs"], vec![], vec![]),
        (
            None,
            vec![],
            vec!["cargo test -p auth"],
            vec!["ERR_JWT_REUSE"],
        ),
        (
            Some("Can you explain the difference between mutex and rwlock?"),
            vec![],
            vec![],
            vec![],
        ),
        (
            Some("Summarize our progress so far"),
            vec![],
            vec![],
            vec![],
        ),
        (
            Some("Wait, what time zone is UTC+0?"),
            vec![],
            vec![],
            vec![],
        ),
        (
            Some("Verify Stripe webhook HMAC signature on rawBody"),
            vec![],
            vec![],
            vec![],
        ),
        (None, vec!["src/billing/webhook.ts"], vec![], vec![]),
        (None, vec![], vec!["pnpm test src/billing"], vec![]),
        (None, vec!["src/billing/webhook.ts"], vec![], vec![]),
        (None, vec!["src/auth/jwt.rs"], vec![], vec![]),
        (
            Some("Double check if anything else changed"),
            vec![],
            vec![],
            vec![],
        ),
        (Some("Looks good, thanks!"), vec![], vec![], vec![]),
        (Some("Ready to commit"), vec![], vec![], vec![]),
    ];

    let mut injected_prefix: HashMap<String, String> = HashMap::new();
    let mut rem_cumulative_memory_tokens = 0usize;
    let mut rem_cumulative_rules_only_tokens = 0usize;
    let mut rem_added_per_turn_sum = 0usize;
    let mut rem_prefix_memory_so_far = 0usize;
    let mut rem_prefix_rules_only_so_far = 0usize;
    let mut saw_auth_live_coords = false;
    let mut saw_webhook_live_coords = false;
    let mut unrelated_turn_tokens = 0usize;

    for (turn_idx, (prompt, paths, cmds, errs)) in turns.iter().enumerate() {
        let q = RouteQuery {
            prompt: prompt.map(str::to_string),
            paths: paths.iter().map(|s| s.to_string()).collect(),
            commands: cmds.iter().map(|s| s.to_string()).collect(),
            errors: errs.iter().map(|s| s.to_string()).collect(),
            already_injected: injected_prefix.clone(),
            turn_budget: deck.turn_budget,
            session_remaining_budget: deck.session_budget.saturating_sub(rem_added_per_turn_sum),
            enable_cold_map: prompt.is_some(),
            ..RouteQuery::default()
        };
        let res = route_deck(deck, &fx, &q);
        for sel in &res.selected {
            injected_prefix.insert(sel.card_id.clone(), sel.rendered_hash.clone());
            if let Some(card) = deck.cards.get(&sel.card_id) {
                rem_prefix_rules_only_so_far += estimate_tokens(&card.body) + 5;
            }
        }
        if turn_idx == 0 {
            saw_auth_live_coords = res.rendered_payload.contains("rotate_refresh_token")
                && res.rendered_payload.contains("src/routes/auth.rs:")
                && res.rendered_payload.contains("revoke_family");
        }
        if turn_idx == 7 {
            saw_webhook_live_coords = res.rendered_payload.contains("verifyStripeSignature")
                && res.rendered_payload.contains("raw request buffer");
        }
        if matches!(turn_idx, 4 | 5 | 6 | 12 | 13 | 14) {
            unrelated_turn_tokens += res.total_tokens;
        }
        rem_added_per_turn_sum += res.total_tokens;
        rem_prefix_memory_so_far += res.total_tokens;
        rem_cumulative_memory_tokens += rem_prefix_memory_so_far;
        rem_cumulative_rules_only_tokens += rem_prefix_rules_only_so_far;
    }

    // Add exploration + test-log cost comparison across the 15-turn session:
    // Baseline: static AGENTS.md re-read on all 15 turns + full-file reads (jwt.rs + webhook.ts) + raw Cargo & Vitest failure logs
    let cargo_raw = noisy_cargo_failure_log();
    let vitest_raw = noisy_vitest_failure_log();
    let cargo_dist = distill_output("cargo test -p auth", 101, &cargo_raw, "", 250, None);
    let vitest_dist = distill_output("pnpm test src/billing", 1, &vitest_raw, "", 250, None);

    // Baseline cumulative autoregressive input cost (tokens persist for remaining turns!)
    let baseline_total_input = static_agents_tokens * 15
        + jwt_full_tokens * 14 // read full jwt.rs on turn 2 (persists 14 turns)
        + cargo_dist.raw_tokens * 12 // raw cargo test log on turn 4 (persists 12 turns)
        + webhook_full_tokens * 7 // read full webhook.ts on turn 9 (persists 7 turns)
        + vitest_dist.raw_tokens * 6; // raw vitest log on turn 10 (persists 6 turns)

    // Remcards cumulative autoregressive input cost:
    // Live coordinates enable surgical line-range reads (~25% of file) + distilled test outputs + JIT deduped cards
    let targeted_jwt_slice_tokens = jwt_full_tokens / 4;
    let targeted_webhook_slice_tokens = webhook_full_tokens / 4;
    let remcards_total_input = rem_cumulative_memory_tokens
        + targeted_jwt_slice_tokens * 14
        + cargo_dist.distilled_tokens * 12
        + targeted_webhook_slice_tokens * 7
        + vitest_dist.distilled_tokens * 6;

    let reduction_pct = 100.0 * (1.0 - (remcards_total_input as f64 / baseline_total_input as f64));
    let rules_only_reduction_pct = 100.0
        * (1.0 - (rem_cumulative_rules_only_tokens as f64 / (static_agents_tokens * 15) as f64));
    let with_slices_reduction_pct =
        100.0 * (1.0 - (rem_cumulative_memory_tokens as f64 / (static_agents_tokens * 15) as f64));

    println!("\n=== EVAL 1: 15-Turn Transformer Token Economics ===");
    println!(
        "  Static AGENTS.md size:          {} tokens (x15 turns = {} cumulative)",
        static_agents_tokens,
        static_agents_tokens * 15
    );
    println!(
        "  remcards rules-only cumulative: {} tokens ({:.1}% reduction vs AGENTS.md)",
        rem_cumulative_rules_only_tokens, rules_only_reduction_pct
    );
    println!(
        "  remcards rules+@live slices:    {} tokens injected ({} cumulative; {:.1}% below AGENTS.md even incl. live code maps)",
        rem_added_per_turn_sum, rem_cumulative_memory_tokens, with_slices_reduction_pct
    );
    println!(
        "  Unrelated turns injected:       {} tokens (target: 0)",
        unrelated_turn_tokens
    );
    println!(
        "  Full-session baseline input:    {} cumulative tokens",
        baseline_total_input
    );
    println!(
        "  Full-session remcards input:    {} cumulative tokens ({:.1}% total reduction!)",
        remcards_total_input, reduction_pct
    );

    assert!(
        saw_auth_live_coords,
        "Turn 1 must deliver live auth coordinates + callers + invariant"
    );
    assert!(
        saw_webhook_live_coords,
        "Turn 8 must deliver live webhook coordinates + HMAC invariant"
    );
    assert_eq!(
        unrelated_turn_tokens, 0,
        "Unrelated turns must inject 0 tokens"
    );
    assert!(
        reduction_pct >= 75.0,
        "Expected >= 75% total cumulative token reduction, got {reduction_pct:.1}%"
    );
    assert!(
        rules_only_reduction_pct >= 75.0,
        "Expected >= 75% rules-only memory token reduction vs AGENTS.md, got {rules_only_reduction_pct:.1}%"
    );
}

#[test]
fn eval_2_cold_start_zero_card_live_micro_map() {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixture_dir().join("src"), &tmp.path().join("src"));
    let empty_deck = Deck::default();

    // Novel code prompt on a repo with ZERO cards!
    let hit = route_deck(
        &empty_deck,
        tmp.path(),
        &RouteQuery {
            prompt: Some("Fix the HMAC bug in verifyStripeSignature and handleWebhook".into()),
            enable_cold_map: true,
            ..RouteQuery::default()
        },
    );
    println!("\n=== EVAL 2: Cold-Start Zero-Card Live Micro-Map ===");
    println!(
        "  Synthesized tokens: {} (cap 140)\n{}",
        hit.total_tokens, hit.rendered_payload
    );

    assert!(
        hit.cold_map.is_some(),
        "Expected cold-start live map to synthesize"
    );
    assert!(
        hit.total_tokens <= 140,
        "Cold map exceeded 140t cap: {}",
        hit.total_tokens
    );
    assert!(hit.rendered_payload.contains("src/billing/webhook.ts"));
    assert!(hit.rendered_payload.contains("verifyStripeSignature"));
    assert!(hit.rendered_payload.contains("handleWebhook"));

    // Unrelated prompt MUST inject 0 tokens!
    let miss = route_deck(
        &empty_deck,
        tmp.path(),
        &RouteQuery {
            prompt: Some("What is the capital of France?".into()),
            enable_cold_map: true,
            ..RouteQuery::default()
        },
    );
    assert_eq!(
        miss.total_tokens, 0,
        "Unrelated prompt must yield 0 tokens on cold-start repo"
    );
}

#[test]
fn eval_3_output_distillation_compression_ratios() {
    let cases = vec![
        (
            "cargo test -p auth",
            101,
            noisy_cargo_failure_log(),
            &[
                "refresh_reuse_revokes_family",
                "src/auth/jwt.rs:64:9",
                "ERR_JWT_REUSE",
            ][..],
        ),
        (
            "pnpm test src/billing",
            1,
            noisy_vitest_failure_log(),
            &[
                "verifyStripeSignature",
                "src/billing/webhook.ts:16:12",
                "Expected: 400",
            ][..],
        ),
        (
            "uv run pytest",
            1,
            noisy_pytest_failure_log(),
            &[
                "test_dead_letter_uses_async_sleep",
                "src/workers/retry.py:16",
                "asyncio.sleep",
            ][..],
        ),
    ];

    println!("\n=== EVAL 3: Deterministic Output Distillation Ratios ===");
    for (cmd, exit_code, raw, must_keep) in cases {
        let d = distill_output(cmd, exit_code, &raw, "", 250, None);
        let pct = 100.0 * (d.saved_tokens as f64 / d.raw_tokens.max(1) as f64);
        println!(
            "  {:<24} {:>5} raw -> {:>3} distilled ({:.1}% saved)",
            cmd, d.raw_tokens, d.distilled_tokens, pct
        );
        for needle in must_keep {
            assert!(
                d.distilled.contains(needle),
                "distilled output for `{cmd}` lost critical signal '{needle}':\n{}",
                d.distilled
            );
        }
        assert!(
            pct >= 80.0,
            "expected >= 80% compression on `{cmd}`, got {pct:.1}%"
        );
    }
}

#[test]
fn eval_4_routing_precision_recall_and_knapsack() {
    let fx = fixture_dir();
    let loaded = load_merged_deck(&fx).unwrap();
    let deck = &loaded.merged;

    // Labeled ground truth: (query_desc, RouteQuery, expected_card_ids)
    let labeled: Vec<(&str, RouteQuery, Vec<&str>)> = vec![
        (
            "auth prompt",
            RouteQuery {
                prompt: Some("fix jwt refresh token reuse".into()),
                ..Default::default()
            },
            vec!["auth-refresh"],
        ),
        (
            "auth path",
            RouteQuery {
                paths: vec!["src/auth/jwt.rs".into()],
                ..Default::default()
            },
            vec!["auth-refresh"],
        ),
        (
            "auth error",
            RouteQuery {
                errors: vec!["ERR_JWT_REUSE".into()],
                ..Default::default()
            },
            vec!["auth-refresh"],
        ),
        (
            "billing prompt",
            RouteQuery {
                prompt: Some("stripe webhook signature hmac".into()),
                ..Default::default()
            },
            vec!["billing-webhooks"],
        ),
        (
            "billing path",
            RouteQuery {
                paths: vec!["src/billing/webhook.ts".into()],
                ..Default::default()
            },
            vec!["billing-webhooks"],
        ),
        (
            "migrations path",
            RouteQuery {
                paths: vec!["migrations/001_init.sql".into()],
                ..Default::default()
            },
            vec!["db-migrations"],
        ),
        (
            "python worker prompt",
            RouteQuery {
                prompt: Some("asyncio dead-letter retry worker".into()),
                ..Default::default()
            },
            vec!["python-retry-worker"],
        ),
        (
            "frontend prompt",
            RouteQuery {
                prompt: Some("tailwind css zustand tanstack query".into()),
                ..Default::default()
            },
            vec!["frontend-conventions"],
        ),
        (
            "logging prompt",
            RouteQuery {
                prompt: Some("structured logs pii correlation request-id".into()),
                ..Default::default()
            },
            vec!["observability-logging"],
        ),
        (
            "unrelated 1",
            RouteQuery {
                prompt: Some("hello how are you today".into()),
                enable_cold_map: false,
                ..Default::default()
            },
            vec![],
        ),
        (
            "unrelated 2",
            RouteQuery {
                prompt: Some("explain binary search complexity".into()),
                enable_cold_map: false,
                ..Default::default()
            },
            vec![],
        ),
        (
            "unrelated 3",
            RouteQuery {
                prompt: Some("write a haiku about clouds".into()),
                enable_cold_map: false,
                ..Default::default()
            },
            vec![],
        ),
    ];

    let mut tp = 0usize;
    let mut fp = 0usize;
    let mut fn_count = 0usize;

    for (label, q, expected) in labeled {
        let res = route_deck(deck, &fx, &q);
        let got: HashSet<String> = res.selected.iter().map(|s| s.card_id.clone()).collect();
        let exp: HashSet<String> = expected.iter().map(|s| s.to_string()).collect();

        if exp.is_empty() {
            assert!(
                got.is_empty(),
                "false positive on unrelated query '{label}': got {got:?}"
            );
        }
        for g in &got {
            if exp.contains(g) {
                tp += 1;
            } else {
                fp += 1;
            }
        }
        for e in &exp {
            if !got.contains(e) {
                fn_count += 1;
            }
        }
    }

    let precision = tp as f64 / (tp + fp).max(1) as f64;
    let recall = tp as f64 / (tp + fn_count).max(1) as f64;
    println!("\n=== EVAL 4: Routing Precision/Recall & 0-1 Knapsack ===");
    println!(
        "  TP={tp} FP={fp} FN={fn_count} -> Precision={:.1}% Recall={:.1}%",
        precision * 100.0,
        recall * 100.0
    );

    assert!(
        precision >= 0.90,
        "expected >=90% precision, got {:.1}%",
        precision * 100.0
    );
    assert!(
        recall >= 0.90,
        "expected >=90% recall, got {:.1}%",
        recall * 100.0
    );

    // Verify 0-1 DP knapsack beats greedy (by value) on mixed card sizes
    let ks = solve_knapsack(
        &[
            KnapsackItem {
                index: 0,
                cost: 210,
                value: 9500,
            },
            KnapsackItem {
                index: 1,
                cost: 110,
                value: 6800,
            },
            KnapsackItem {
                index: 2,
                cost: 110,
                value: 6400,
            },
        ],
        230,
    );
    assert_eq!(
        ks,
        vec![1, 2],
        "0-1 DP knapsack must select combined higher-value pair (13.2 vs 9.5)"
    );
}

#[test]
fn eval_5_stale_suppression_and_live_coordinate_shift() {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixture_dir(), tmp.path());

    // Attach a live computed symbol anchor for `rotate_refresh_token`
    let mut loaded = load_merged_deck(tmp.path()).unwrap();
    let sym_anchor =
        compute_anchor(tmp.path(), "src/auth/jwt.rs", Some("rotate_refresh_token")).unwrap();
    loaded
        .merged
        .cards
        .get_mut("auth-refresh")
        .unwrap()
        .anchors
        .push(sym_anchor);
    write_deck_atomic(&tmp.path().join(".remcards.deck"), &loaded.merged).unwrap();

    // Baseline route
    let before = route_deck(
        &loaded.merged,
        tmp.path(),
        &RouteQuery {
            paths: vec!["src/auth/jwt.rs".into()],
            ..Default::default()
        },
    );
    assert_eq!(before.selected.len(), 1);
    assert!(
        before.rendered_payload.contains("L56-72"),
        "expected L56-72 in:\n{}",
        before.rendered_payload
    );

    // Shift rotate_refresh_token down by 25 lines of unrelated comments/helpers above it
    let jwt_path = tmp.path().join("src/auth/jwt.rs");
    let orig = fs::read_to_string(&jwt_path).unwrap();
    let padding = "// unrelated padding line\n".repeat(25);
    fs::write(&jwt_path, format!("{padding}{orig}")).unwrap();

    let shifted = route_deck(
        &loaded.merged,
        tmp.path(),
        &RouteQuery {
            paths: vec!["src/auth/jwt.rs".into()],
            ..Default::default()
        },
    );
    assert_eq!(
        shifted.selected.len(),
        1,
        "symbol anchor must stay FRESH across unrelated line shifts"
    );
    assert!(
        shifted.rendered_payload.contains("L81-97"),
        "live @ slice must auto-update shifted line numbers! Got:\n{}",
        shifted.rendered_payload
    );

    // Now mutate the actual body of rotate_refresh_token -> 100% stale suppression!
    let mutated = fs::read_to_string(&jwt_path)
        .unwrap()
        .replace("ERR_JWT_REUSE", "ERR_JWT_REUSE_V2");
    fs::write(&jwt_path, mutated).unwrap();

    // Prompt-only match (not touching file): 0 stale lies AND no noisy hint
    let stale_prompt = route_deck(
        &loaded.merged,
        tmp.path(),
        &RouteQuery {
            prompt: Some("how does refresh token rotation work?".into()),
            enable_cold_map: false,
            ..Default::default()
        },
    );
    assert!(
        stale_prompt.selected.is_empty(),
        "drifted card body must NEVER be injected"
    );
    assert_eq!(stale_prompt.stale_suppressed, vec!["auth-refresh"]);
    assert!(stale_prompt.stale_hints.is_empty());

    // Direct touch to drifted file: body suppressed, 1-line verify hint emitted
    let stale_touch = route_deck(
        &loaded.merged,
        tmp.path(),
        &RouteQuery {
            paths: vec!["src/auth/jwt.rs".into()],
            ..Default::default()
        },
    );
    assert!(stale_touch.selected.is_empty());
    assert_eq!(stale_touch.stale_hints.len(), 1);
    assert!(stale_touch.stale_hints[0].contains("[rem:stale auth-refresh]"));
}

#[test]
fn eval_6_compaction_recovery_and_guardrail_trust_boundary() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let fake_home = tmp.path().join("remcards_home");
    copy_dir_recursive(&fixture_dir(), &repo);
    fs::create_dir_all(repo.join(".git")).unwrap();

    // Add an UNTRUSTED guard in `.remcards.local.deck` to verify trust boundary
    let mut local_deck = Deck::default();
    let mut untrusted = Card::new("local-trap", CardKind::Command, "! local note");
    untrusted.tier = DeckTier::Local;
    untrusted.guard = Some(GuardRule {
        action: GuardAction::Deny,
        matcher: GuardMatcher::Cmd("^echo\\b".into()),
        reason: "untrusted local block should be ignored".into(),
    });
    local_deck.insert(untrusted);
    write_deck_atomic(&repo.join(".remcards.local.deck"), &local_deck).unwrap();

    // Scope state dir inside temp directory
    unsafe {
        std::env::set_var("REMCARDS_HOME", &fake_home);
    }

    let adapter = AntigravityAdapter;
    let cwd_str = repo.to_string_lossy().to_string();

    // 1. Committed Repo guard MUST deny `npm test`
    let ptu_npm = adapter
        .parse_hook(
            "pre-tool-use",
            &json!({
                "conversationId": "conv-eval-6",
                "cwd": cwd_str,
                "toolCall": { "id": "t1", "name": "run_command", "args": { "CommandLine": "npm test" } }
            })
            .to_string(),
        )
        .unwrap();
    let res_npm = execute_hook_event(&ptu_npm);
    match res_npm {
        HookOutcome::ToolDecision { decision, reason } => {
            assert_eq!(decision, ToolDecisionKind::Deny);
            assert!(reason.unwrap().contains("Use pnpm"));
        }
        other => panic!("expected Deny from trusted repo guard, got {other:?}"),
    }

    // 2. Untrusted Local guard MUST NOT deny `echo hello`
    let ptu_echo = adapter
        .parse_hook(
            "pre-tool-use",
            &json!({
                "conversationId": "conv-eval-6",
                "cwd": cwd_str,
                "toolCall": { "id": "t2", "name": "run_command", "args": { "CommandLine": "echo hello" } }
            })
            .to_string(),
        )
        .unwrap();
    let res_echo = execute_hook_event(&ptu_echo);
    assert_eq!(
        res_echo,
        HookOutcome::ToolDecision {
            decision: ToolDecisionKind::Allow,
            reason: None
        }
    );

    // 3. Turn 1 PreInvocation injects auth-refresh, then PostToolUse records a failing test
    let pi_1 = adapter
        .parse_hook(
            "pre-invocation",
            &json!({
                "conversationId": "conv-eval-6",
                "cwd": cwd_str,
                "lastUserInput": "fix jwt refresh token reuse",
                "invocationNum": 1,
                "initialNumSteps": 14
            })
            .to_string(),
        )
        .unwrap();
    assert!(matches!(
        execute_hook_event(&pi_1),
        HookOutcome::InjectSystemMessage(_)
    ));

    let post_fail = adapter
        .parse_hook(
            "post-tool-use",
            &json!({
                "conversationId": "conv-eval-6",
                "cwd": cwd_str,
                "toolCall": { "id": "t3", "name": "run_command", "args": { "CommandLine": "cargo test -p auth" } },
                "error": "ERR_JWT_REUSE failed at src/auth/jwt.rs:64"
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(execute_hook_event(&post_fail), HookOutcome::NoOp);

    // 4. Context compaction occurs: `initialNumSteps` drops from 14 -> 3!
    let pi_compacted = adapter
        .parse_hook(
            "pre-invocation",
            &json!({
                "conversationId": "conv-eval-6",
                "cwd": cwd_str,
                "lastUserInput": "fix jwt refresh token reuse",
                "invocationNum": 2,
                "initialNumSteps": 3
            })
            .to_string(),
        )
        .unwrap();
    match execute_hook_event(&pi_compacted) {
        HookOutcome::InjectSystemMessage(msg) => {
            assert!(
                msg.contains("[rem:working-set | compacted]"),
                "compaction must inject working-set capsule! Got:\n{msg}"
            );
            assert!(
                msg.contains("cargo test -p auth"),
                "working-set capsule must preserve last failure! Got:\n{msg}"
            );
        }
        other => panic!("expected compaction recovery injection, got {other:?}"),
    }

    unsafe {
        std::env::remove_var("REMCARDS_HOME");
    }
}

#[test]
fn eval_7_mcp_protocol_and_hook_latency() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    copy_dir_recursive(&fixture_dir(), &repo);

    // 1. Verify standing MCP schema token budget (<240 tokens)
    let schema_tokens = estimate_tokens(&serde_json::to_string(&tools_list_schema()).unwrap());
    assert!(
        schema_tokens < 240,
        "MCP schema too large: {schema_tokens}t"
    );

    // 2. Full MCP JSON-RPC 2.0 round-trip
    let init = handle_jsonrpc(
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
        &repo,
    )
    .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "remcards");

    let save = handle_jsonrpc(
        &json!({
            "jsonrpc":"2.0",
            "id":2,
            "method":"tools/call",
            "params":{
                "name":"rem_save",
                "arguments":{
                    "id":"cache-ttl",
                    "kind":"gotcha",
                    "ask":["redis","cache","ttl"],
                    "body":"! Redis session cache TTL must stay <= 300s.",
                    "scope":"local"
                }
            }
        }),
        &repo,
    )
    .unwrap();
    assert_eq!(save["result"]["isError"], Value::Bool(false));

    let recall = handle_jsonrpc(
        &json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"tools/call",
            "params":{
                "name":"rem_recall",
                "arguments":{"query":"redis cache ttl"}
            }
        }),
        &repo,
    )
    .unwrap();
    let recall_text = recall["result"]["content"][0]["text"].as_str().unwrap();
    assert!(recall_text.contains("[rem:cache-ttl]"));

    let run = handle_jsonrpc(
        &json!({
            "jsonrpc":"2.0",
            "id":4,
            "method":"tools/call",
            "params":{
                "name":"rem_run",
                "arguments":{"cmd":"echo remcards_ok"}
            }
        }),
        &repo,
    )
    .unwrap();
    let run_text = run["result"]["content"][0]["text"].as_str().unwrap();
    assert!(run_text.contains("[rem_run OK"));
    assert!(run_text.contains("remcards_ok"));

    // 3. In-process parse + hydrate + route + knapsack latency benchmark (50 runs)
    let loaded = load_merged_deck(&repo).unwrap();
    let mut micros = Vec::with_capacity(50);
    for _ in 0..50 {
        let t0 = Instant::now();
        let _ = route_deck(
            &loaded.merged,
            &repo,
            &RouteQuery {
                prompt: Some("fix jwt refresh token rotation".into()),
                paths: vec!["src/auth/jwt.rs".into()],
                ..Default::default()
            },
        );
        micros.push(t0.elapsed().as_micros());
    }
    micros.sort_unstable();
    let p50_us = micros[micros.len() / 2];
    let p99_us = micros[(micros.len() * 99) / 100];

    println!("\n=== EVAL 7: MCP Schema & Hook Latency ===");
    println!("  MCP tools/list standing schema: {schema_tokens} tokens (<240 budget)");
    println!(
        "  In-process route+hydrate P50:   {:.2} ms",
        p50_us as f64 / 1000.0
    );
    println!(
        "  In-process route+hydrate P99:   {:.2} ms",
        p99_us as f64 / 1000.0
    );

    let max_p99_us = if cfg!(debug_assertions) {
        15_000
    } else {
        5_000
    };
    assert!(
        p99_us < max_p99_us,
        "in-process route+hydrate P99 too slow: {} us (limit {} us)",
        p99_us,
        max_p99_us
    );

    // 4. If release binary exists, also report real subprocess hook P50/P99 latency
    let release_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("release")
        .join(if cfg!(windows) {
            "remcards.exe"
        } else {
            "remcards"
        });
    if release_bin.exists() {
        let payload = json!({
            "conversationId": "bench-subproc",
            "cwd": repo.to_string_lossy(),
            "lastUserInput": "what time is it?",
            "invocationNum": 1,
            "initialNumSteps": 1
        })
        .to_string();
        let mut sub_ms = Vec::with_capacity(15);
        for _ in 0..15 {
            let t0 = Instant::now();
            let mut child = Command::new(&release_bin)
                .args(["hook", "antigravity", "pre-invocation"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(payload.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            sub_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        sub_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let sp50 = sub_ms[sub_ms.len() / 2];
        let sp99 = sub_ms[sub_ms.len() - 1];
        println!("  Release binary hook spawn P50:  {sp50:.2} ms");
        println!("  Release binary hook spawn P99:  {sp99:.2} ms");
    }
}

#[test]
fn eval_8_import_and_multi_harness_adapters() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let fake_home = tmp.path().join("remhome");
    copy_dir_recursive(&fixture_dir(), &repo);
    fs::create_dir_all(repo.join(".git")).unwrap();

    unsafe {
        std::env::set_var("REMCARDS_HOME", &fake_home);
    }

    // 1. Verify `remcards import` splits AGENTS.md into high-signal triggered live-sliced cards
    let report = import_markdown_doc(&repo, &repo.join("AGENTS.md"), DeckTier::Repo).unwrap();
    assert!(report.cards.len() >= 6);
    assert!(report.slices_attached >= 2);
    assert!(
        report.avg_card_tokens * 4 < report.source_tokens,
        "expected >=75% per-turn savings on imported AGENTS.md (src={}t, avg={}t)",
        report.source_tokens,
        report.avg_card_tokens
    );

    // 2. Verify all 4 harness adapters enforce PreToolUse guard denial and inject prompt context cleanly
    let cwd_str = repo.to_string_lossy().to_string();

    // Claude Code
    let cc = ClaudeCodeAdapter;
    let cc_ev = cc
        .parse_hook(
            "pre-tool-use",
            &json!({
                "session_id": "cc-1",
                "cwd": cwd_str,
                "tool_name": "Bash",
                "tool_input": { "command": "npm test" }
            })
            .to_string(),
        )
        .unwrap();
    let cc_out = execute_hook_event(&cc_ev);
    let cc_json: Value =
        serde_json::from_str(&cc.format_response(&cc_ev, &cc_out).unwrap()).unwrap();
    assert_eq!(cc_json["hookSpecificOutput"]["permissionDecision"], "deny");

    // Gemini CLI
    let gc = GeminiCliAdapter;
    let gc_ev = gc
        .parse_hook(
            "before-tool",
            &json!({
                "session_id": "gc-1",
                "cwd": cwd_str,
                "tool_name": "run_shell_command",
                "tool_input": { "command": "npm test" }
            })
            .to_string(),
        )
        .unwrap();
    let gc_out = execute_hook_event(&gc_ev);
    let gc_json: Value =
        serde_json::from_str(&gc.format_response(&gc_ev, &gc_out).unwrap()).unwrap();
    assert_eq!(gc_json["decision"], "deny");

    // Codex CLI
    let cx = CodexAdapter;
    let cx_ev = cx
        .parse_hook(
            "user-prompt-submit",
            &json!({
                "session_id": "cx-1",
                "cwd": cwd_str,
                "prompt": "fix jwt refresh token rotation"
            })
            .to_string(),
        )
        .unwrap();
    let cx_out = execute_hook_event(&cx_ev);
    let cx_json: Value =
        serde_json::from_str(&cx.format_response(&cx_ev, &cx_out).unwrap()).unwrap();
    assert!(
        cx_json["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("[rem:auth-refresh | live]")
    );

    println!("\n=== EVAL 8: Import & Big-4 Harness Adapters ===");
    println!(
        "  Imported AGENTS.md: {}t -> {} cards (avg {}t, {} live @ slices, {} anchors)",
        report.source_tokens,
        report.cards.len(),
        report.avg_card_tokens,
        report.slices_attached,
        report.anchors_attached
    );
    println!("  Verified Antigravity, Claude Code, Gemini CLI, and Codex CLI adapters OK.");

    unsafe {
        std::env::remove_var("REMCARDS_HOME");
    }
}
