use clap::{Parser, Subcommand, ValueEnum};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::adapters::antigravity::AntigravityAdapter;
use crate::adapters::claude_code::ClaudeCodeAdapter;
use crate::adapters::codex::CodexAdapter;
use crate::adapters::gemini_cli::GeminiCliAdapter;
use crate::adapters::{HarnessAdapter, InstallScope, execute_hook_event};
use crate::anchor::{AnchorStatus, compute_anchor, refresh_card_anchors, verify_card_anchors};
use crate::deck::layer::{LOCAL_DECK_FILE, load_single_deck};
use crate::deck::parser::parse_slice;
use crate::deck::{
    CARD_SOFT_WARN_TOKENS, Card, CardKind, Deck, DeckPaths, DeckTier, SliceSpec, Triggers,
    estimate_tokens, find_repo_root, load_merged_deck, normalize_rel_path,
    validate_card_body_budget, validate_card_id, write_deck_atomic,
};
use crate::distill::{DEFAULT_DISTILL_BUDGET, run_and_distill};
use crate::hydrate::hydrate_slice;
use crate::import::{import_markdown_doc, render_pointer_stub};
use crate::mcp;
use crate::router::{RouteQuery, route_deck};
use crate::scanner::{merge_scanned_into_deck, scan_repo};
use crate::state::{
    MetricEvent, append_metric, compute_roi_multipliers, compute_stats, now_unix_secs,
    read_candidates, runs_log_dir,
};

#[derive(Debug, Parser)]
#[command(
    name = "remcards",
    version,
    about = "AI-native context efficiency engine: live code coordinates, surprisal memory, and distilled workflow execution"
)]
pub struct Cli {
    /// Override working directory
    #[arg(long, global = true)]
    pub cwd: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ScopeArg {
    Local,
    Repo,
    Global,
}

impl From<ScopeArg> for DeckTier {
    fn from(s: ScopeArg) -> Self {
        match s {
            ScopeArg::Local => DeckTier::Local,
            ScopeArg::Repo => DeckTier::Repo,
            ScopeArg::Global => DeckTier::Global,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum AdapterArg {
    Antigravity,
    ClaudeCode,
    GeminiCli,
    Codex,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Initialize .remcards.deck in the current repo and optionally run cold-start scan
    Init {
        /// Populate starter cards via deterministic zero-LLM repo scan
        #[arg(long, default_value_t = true)]
        scan: bool,
        /// Skip updating .gitignore with .remcards.local.deck
        #[arg(long)]
        no_gitignore: bool,
    },
    /// Run deterministic zero-LLM repo scan to preview or write starter cards
    Scan {
        /// Write scanned cards into the selected deck tier
        #[arg(long, value_enum)]
        write: Option<ScopeArg>,
    },
    /// Convert a bloated CLAUDE.md / AGENTS.md / GEMINI.md into trigger-gated live-sliced cards
    Import {
        /// Path to Markdown instruction file (auto-detects CLAUDE.md, AGENTS.md, or GEMINI.md if omitted)
        file: Option<PathBuf>,
        /// Write imported cards into the chosen deck tier (omit for safe dry-run preview)
        #[arg(long, value_enum)]
        write: Option<ScopeArg>,
        /// Replace the original file with a ~55-token pointer stub (requires --write; backs up original first)
        #[arg(long)]
        stub: bool,
    },
    /// Install native hooks and 3-tool MCP server for an AI coding assistant
    Install {
        #[arg(value_enum)]
        adapter: AdapterArg,
        /// Install globally (machine-wide) instead of workspace-local
        #[arg(long)]
        global: bool,
    },
    /// Fast-path synchronous lifecycle hook entrypoint (reads stdin JSON, emits stdout JSON)
    Hook {
        #[arg(value_enum)]
        adapter: AdapterArg,
        /// Event name (session-start, pre-invocation, pre-tool-use, post-tool-use, stop)
        event: String,
    },
    /// Run the ultra-compact 3-tool MCP stdio server (rem_recall, rem_save, rem_run)
    Mcp,
    /// Query the merged deck + live slices from the terminal
    Recall {
        /// Free-text prompt or query
        query: Option<String>,
        #[arg(long)]
        path: Vec<String>,
        #[arg(long)]
        cmd: Vec<String>,
        #[arg(long)]
        err: Vec<String>,
        #[arg(long, default_value_t = 300)]
        budget: usize,
        /// Print detailed signal scoring, anchor checks, and knapsack selection diagnostics
        #[arg(long)]
        explain: bool,
        /// Disable cold-start zero-card live micro-map fallback
        #[arg(long)]
        no_cold_map: bool,
    },
    /// Execute a named deck workflow or shell command with lossless-signal output distillation
    Run {
        /// Named workflow from deck (e.g. `test`), or shell command when `--cmd` is set
        target: String,
        /// Treat target as a raw shell command instead of a named deck workflow
        #[arg(long)]
        cmd: bool,
        #[arg(long, default_value_t = DEFAULT_DISTILL_BUDGET)]
        budget: usize,
    },
    /// Preview a live @ coordinate slice for any source file
    Slice {
        path: String,
        #[arg(long, value_delimiter = ',')]
        symbols: Vec<String>,
        #[arg(long)]
        callers: bool,
    },
    /// Add or update a card from the command line
    Add {
        id: String,
        #[arg(long, default_value = "workflow")]
        kind: String,
        #[arg(long, value_delimiter = ',')]
        paths: Vec<String>,
        #[arg(long)]
        cmd: Option<String>,
        #[arg(long)]
        err: Option<String>,
        #[arg(long, value_delimiter = ',')]
        ask: Vec<String>,
        #[arg(long)]
        slice: Vec<String>,
        #[arg(long)]
        anchor: Vec<String>,
        #[arg(long, value_enum, default_value_t = ScopeArg::Repo)]
        scope: ScopeArg,
        /// Card body text (use terse `!`, `X`, `>` lines)
        #[arg(long)]
        body: String,
    },
    /// List cards across all loaded deck tiers
    List,
    /// Validate deck syntax, verify all SHA-256 anchors, and optionally refresh verified anchors
    Doctor {
        /// Refresh stale anchor hashes from current files on disk
        #[arg(long)]
        refresh: bool,
    },
    /// Show local ROI and token-savings statistics
    Stats {
        #[arg(long)]
        json: bool,
    },
    /// Identify stale or low-ROI dead-weight cards (dry-run by default)
    Prune {
        /// Actually remove flagged local cards
        #[arg(long)]
        apply: bool,
    },
    /// Review empirically captured prior-violation candidates from session friction
    Inbox,
    /// Promote a proven card from .remcards.local.deck into git-tracked .remcards.deck
    Promote { id: String },
}

pub fn run(cli: Cli) -> Result<(), String> {
    let cwd = cli
        .cwd
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    match cli.command {
        Commands::Init { scan, no_gitignore } => cmd_init(&cwd, scan, no_gitignore),
        Commands::Scan { write } => cmd_scan(&cwd, write),
        Commands::Import { file, write, stub } => cmd_import(&cwd, file, write, stub),
        Commands::Install { adapter, global } => cmd_install(&cwd, adapter, global),
        Commands::Hook { adapter, event } => cmd_hook(adapter, &event),
        Commands::Mcp => mcp::run_stdio_server(cwd).map_err(|e| e.to_string()),
        Commands::Recall {
            query,
            path,
            cmd,
            err,
            budget,
            explain,
            no_cold_map,
        } => cmd_recall(&cwd, query, path, cmd, err, budget, explain, !no_cold_map),
        Commands::Run {
            target,
            cmd,
            budget,
        } => cmd_run(&cwd, &target, cmd, budget),
        Commands::Slice {
            path,
            symbols,
            callers,
        } => cmd_slice(&cwd, &path, symbols, callers),
        Commands::Add {
            id,
            kind,
            paths,
            cmd,
            err,
            ask,
            slice,
            anchor,
            scope,
            body,
        } => cmd_add(
            &cwd,
            &id,
            &kind,
            paths,
            cmd,
            err,
            ask,
            slice,
            anchor,
            scope.into(),
            &body,
        ),
        Commands::List => cmd_list(&cwd),
        Commands::Doctor { refresh } => cmd_doctor(&cwd, refresh),
        Commands::Stats { json } => cmd_stats(&cwd, json),
        Commands::Prune { apply } => cmd_prune(&cwd, apply),
        Commands::Inbox => cmd_inbox(&cwd),
        Commands::Promote { id } => cmd_promote(&cwd, &id),
    }
}

fn cmd_init(cwd: &Path, do_scan: bool, no_gitignore: bool) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let paths = DeckPaths::for_repo(&repo_root);
    let mut deck = load_single_deck(&paths.repo_deck, DeckTier::Repo)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();

    let mut added = Vec::new();
    if do_scan {
        let report = scan_repo(&repo_root, DeckTier::Repo);
        added = merge_scanned_into_deck(&mut deck, report.generated);
    }

    write_deck_atomic(&paths.repo_deck, &deck).map_err(|e| e.to_string())?;

    if !no_gitignore {
        ensure_gitignore_entry(&repo_root, LOCAL_DECK_FILE)?;
    }

    println!(
        "Initialized {} ({} card(s) total, {} newly scanned).",
        paths.repo_deck.display(),
        deck.cards.len(),
        added.len()
    );
    if !added.is_empty() {
        println!("Added cards: {}", added.join(", "));
    }
    Ok(())
}

fn ensure_gitignore_entry(repo_root: &Path, entry: &str) -> Result<(), String> {
    let gi = repo_root.join(".gitignore");
    if gi.exists() {
        let content = fs::read_to_string(&gi).map_err(|e| e.to_string())?;
        if content.lines().any(|l| l.trim() == entry) {
            return Ok(());
        }
        let mut f = OpenOptions::new()
            .append(true)
            .open(&gi)
            .map_err(|e| e.to_string())?;
        if !content.is_empty() && !content.ends_with('\n') {
            writeln!(f).map_err(|e| e.to_string())?;
        }
        writeln!(f, "{entry}").map_err(|e| e.to_string())?;
    } else if repo_root.join(".git").exists() {
        fs::write(&gi, format!("{entry}\n")).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn cmd_scan(cwd: &Path, write: Option<ScopeArg>) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let tier: DeckTier = write.map(Into::into).unwrap_or(DeckTier::Repo);
    let report = scan_repo(&repo_root, tier);

    if report.generated.is_empty() {
        println!("No starter cards detected in {}", repo_root.display());
        return Ok(());
    }

    if let Some(scope) = write {
        let tier: DeckTier = scope.into();
        let paths = DeckPaths::for_repo(&repo_root);
        let target = paths.path_for_tier(tier);
        let mut deck = load_single_deck(target, tier)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        let added = merge_scanned_into_deck(&mut deck, report.generated);
        write_deck_atomic(target, &deck).map_err(|e| e.to_string())?;
        println!(
            "Wrote {} new card(s) to {} (skipped existing IDs).",
            added.len(),
            target.display()
        );
    } else {
        let mut preview = Deck::default();
        merge_scanned_into_deck(&mut preview, report.generated);
        print!("{}", crate::deck::serialize_deck(&preview));
        for (doc, tok) in &report.existing_docs_audit {
            eprintln!(
                "[remcards audit] {doc} is ~{tok} tokens/turn (~{} cumulative tokens over 15 turns) — split high-surprisal sections into trigger-gated cards in .remcards.deck.",
                tok * 15
            );
        }
    }
    Ok(())
}

fn cmd_import(
    cwd: &Path,
    file: Option<PathBuf>,
    write: Option<ScopeArg>,
    stub: bool,
) -> Result<(), String> {
    if stub && write.is_none() {
        return Err(
            "`--stub` requires `--write repo` or `--write local` so rules are persisted first."
                .to_string(),
        );
    }
    let repo_root = find_repo_root(cwd);
    let doc_path = match file {
        Some(p) => {
            if p.is_absolute() {
                p
            } else if cwd.join(&p).exists() {
                cwd.join(&p)
            } else {
                repo_root.join(&p)
            }
        }
        None => ["CLAUDE.md", "AGENTS.md", "GEMINI.md"]
            .iter()
            .map(|name| repo_root.join(name))
            .find(|p| p.exists())
            .ok_or_else(|| {
                "no CLAUDE.md, AGENTS.md, or GEMINI.md found — specify a file path explicitly"
                    .to_string()
            })?,
    };

    let tier: DeckTier = write.map(Into::into).unwrap_or(DeckTier::Repo);
    let report = import_markdown_doc(&repo_root, &doc_path, tier)?;

    if report.cards.is_empty() {
        println!("No importable sections found in {}", doc_path.display());
        return Ok(());
    }

    let est_single_turn_savings = if report.source_tokens > 0 {
        100.0 * (1.0 - (report.avg_card_tokens as f64 / report.source_tokens as f64))
    } else {
        0.0
    };

    if let Some(scope) = write {
        let tier: DeckTier = scope.into();
        let paths = DeckPaths::for_repo(&repo_root);
        let target = paths.path_for_tier(tier);
        let mut deck = load_single_deck(target, tier)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        let added = merge_scanned_into_deck(&mut deck, report.cards.clone());
        write_deck_atomic(target, &deck).map_err(|e| e.to_string())?;
        println!(
            "Imported {} new card(s) from {} (~{}t -> avg {}t/card, {:.1}% per-turn reduction; {} live slices, {} SHA-256 anchors) into {}.",
            added.len(),
            report.source_file,
            report.source_tokens,
            report.avg_card_tokens,
            est_single_turn_savings,
            report.slices_attached,
            report.anchors_attached,
            target.display()
        );

        if stub {
            let file_name = doc_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("AGENTS.md");
            let backup_name = format!("{file_name}.pre-remcards.bak");
            let backup_path = doc_path.with_file_name(&backup_name);
            fs::copy(&doc_path, &backup_path).map_err(|e| format!("backup failed: {e}"))?;
            let stub_text =
                render_pointer_stub(&report.source_file, report.cards.len(), &backup_name);
            fs::write(&doc_path, &stub_text).map_err(|e| format!("stub write failed: {e}"))?;
            println!(
                "Replaced {} with ~{}t pointer stub (original backed up to {}).",
                doc_path.display(),
                estimate_tokens(&stub_text),
                backup_path.display()
            );
        }
    } else {
        let mut preview = Deck::default();
        merge_scanned_into_deck(&mut preview, report.cards.clone());
        print!("{}", crate::deck::serialize_deck(&preview));
        eprintln!(
            "\n[remcards import preview] {}: ~{}t/turn -> {} cards (avg {}t/card, ~{:.1}% per-turn savings; {} live @ slices, {} SHA-256 anchors). Pass `--write repo` (and optional `--stub`) to apply.",
            report.source_file,
            report.source_tokens,
            report.cards.len(),
            report.avg_card_tokens,
            est_single_turn_savings,
            report.slices_attached,
            report.anchors_attached
        );
    }
    Ok(())
}

fn cmd_install(cwd: &Path, adapter: AdapterArg, global: bool) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let bin_path = std::env::current_exe().map_err(|e| e.to_string())?;
    let scope = if global {
        InstallScope::Global
    } else {
        InstallScope::Workspace
    };

    let report = match adapter {
        AdapterArg::Antigravity => AntigravityAdapter.install(scope, &repo_root, &bin_path)?,
        AdapterArg::ClaudeCode => ClaudeCodeAdapter.install(scope, &repo_root, &bin_path)?,
        AdapterArg::GeminiCli => GeminiCliAdapter.install(scope, &repo_root, &bin_path)?,
        AdapterArg::Codex => CodexAdapter.install(scope, &repo_root, &bin_path)?,
    };

    println!(
        "Installed {} integration at {}",
        report.adapter,
        report.target_dir.display()
    );
    for f in report.files_written {
        println!("  - {}", f.display());
    }
    Ok(())
}

fn cmd_hook(adapter: AdapterArg, event: &str) -> Result<(), String> {
    let mut raw = String::new();
    io::stdin()
        .read_to_string(&mut raw)
        .map_err(|e| e.to_string())?;

    let adapter_impl: &dyn HarnessAdapter = match adapter {
        AdapterArg::Antigravity => &AntigravityAdapter,
        AdapterArg::ClaudeCode => &ClaudeCodeAdapter,
        AdapterArg::GeminiCli => &GeminiCliAdapter,
        AdapterArg::Codex => &CodexAdapter,
    };

    let parsed = adapter_impl.parse_hook(event, &raw)?;
    let outcome = execute_hook_event(&parsed);
    let json_out = adapter_impl.format_response(&parsed, &outcome)?;
    println!("{json_out}");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_recall(
    cwd: &Path,
    query: Option<String>,
    paths: Vec<String>,
    cmds: Vec<String>,
    errs: Vec<String>,
    budget: usize,
    explain: bool,
    enable_cold_map: bool,
) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let loaded = load_merged_deck(&repo_root).map_err(|e| e.to_string())?;
    let rq = RouteQuery {
        prompt: query,
        paths,
        commands: cmds,
        errors: errs,
        turn_budget: budget,
        session_remaining_budget: budget,
        roi_multipliers: compute_roi_multipliers(&repo_root, &loaded.merged),
        enable_cold_map,
        cold_map_mode: crate::hydrate::ColdMapMode::ExplicitRecall,
        ..RouteQuery::default()
    };

    let res = route_deck(&loaded.merged, &repo_root, &rq);
    if explain {
        println!(
            "=== remcards recall explain (budget: {budget}t, used: {}t) ===",
            res.total_tokens
        );
        for d in &res.diagnostics {
            println!(
                "  [{:<18}] {:<24} score={:5.2}  tokens={:3}  ({})",
                d.status,
                d.card_id,
                d.score,
                d.tokens,
                d.reasons.join(", ")
            );
        }
        if let Some(cm) = &res.cold_map {
            println!(
                "  [cold-map          ] __live_map__             tokens={:3}  files={}",
                cm.tokens,
                cm.matched_files.join(", ")
            );
        }
        println!();
    }

    if res.rendered_payload.is_empty() {
        println!("(0 tokens — no matching cards)");
    } else {
        println!("{}", res.rendered_payload);
    }
    Ok(())
}

fn cmd_run(cwd: &Path, target: &str, raw_cmd: bool, budget: usize) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let command = if raw_cmd {
        target.to_string()
    } else {
        let loaded = load_merged_deck(&repo_root).map_err(|e| e.to_string())?;
        if let Some((_, wf)) = loaded.merged.find_workflow(target) {
            wf.command
                .split("  #")
                .next()
                .unwrap_or(&wf.command)
                .trim()
                .to_string()
        } else {
            return Err(format!(
                "workflow '{target}' not found in deck (pass `--cmd` to run raw shell command)"
            ));
        }
    };

    let log_dir = runs_log_dir(&repo_root);
    let run_dir = if raw_cmd { cwd } else { &repo_root };
    let res =
        run_and_distill(&command, run_dir, Some(&log_dir), budget).map_err(|e| e.to_string())?;

    append_metric(
        &repo_root,
        &MetricEvent::DistillRun {
            ts: now_unix_secs(),
            command,
            raw_tokens: res.raw_tokens,
            distilled_tokens: res.distilled_tokens,
            saved_tokens: res.saved_tokens,
            exit_code: res.exit_code,
        },
    );

    println!("{}", res.distilled);
    if res.saved_tokens > 0 {
        eprintln!(
            "[remcards distill: {} raw -> {} distilled ({} tokens saved)]",
            res.raw_tokens, res.distilled_tokens, res.saved_tokens
        );
    }

    if res.exit_code != 0 {
        std::process::exit(res.exit_code);
    }
    Ok(())
}

fn cmd_slice(cwd: &Path, path: &str, symbols: Vec<String>, callers: bool) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let spec = SliceSpec {
        path: normalize_rel_path(path),
        symbols,
        include_callers: callers,
    };
    let hydrated = hydrate_slice(&spec, &repo_root, 12);
    println!("{}", hydrated.rendered);
    eprintln!(
        "[remcards slice: {} tokens]",
        estimate_tokens(&hydrated.rendered)
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_add(
    cwd: &Path,
    id: &str,
    kind_str: &str,
    paths: Vec<String>,
    cmd: Option<String>,
    err: Option<String>,
    ask: Vec<String>,
    slices: Vec<String>,
    anchors: Vec<String>,
    tier: DeckTier,
    body: &str,
) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    validate_card_id(id)?;
    let (tokens, warn) = validate_card_body_budget(id, body).map_err(|e| e.to_string())?;
    let kind =
        CardKind::parse(kind_str).ok_or_else(|| format!("invalid card kind '{kind_str}'"))?;

    let mut card = Card::new(id, kind, body);
    card.tier = tier;
    card.triggers = Triggers {
        paths: paths.into_iter().map(|p| normalize_rel_path(&p)).collect(),
        cmd,
        err,
        ask: ask.into_iter().map(|s| s.to_ascii_lowercase()).collect(),
        always: false,
    };
    for s in slices {
        card.slices
            .push(parse_slice(&s, 1).map_err(|e| e.to_string())?);
    }
    for a in anchors {
        let (p, sym) = if let Some((p, sym)) = a.split_once("::") {
            (normalize_rel_path(p), Some(sym.trim()))
        } else {
            (normalize_rel_path(&a), None)
        };
        let computed = compute_anchor(&repo_root, &p, sym).map_err(|e| e.to_string())?;
        card.anchors.push(computed);
    }

    let deck_paths = DeckPaths::for_repo(&repo_root);
    let target = deck_paths.path_for_tier(tier);
    let mut deck = load_single_deck(target, tier)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    deck.insert(card);
    write_deck_atomic(target, &deck).map_err(|e| e.to_string())?;

    println!("Saved card '{id}' ({tokens}t) to {}", target.display());
    if warn {
        eprintln!("warning: card '{id}' exceeds soft budget of {CARD_SOFT_WARN_TOKENS} tokens");
    }
    Ok(())
}

fn cmd_list(cwd: &Path) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let loaded = load_merged_deck(&repo_root).map_err(|e| e.to_string())?;
    if loaded.merged.cards.is_empty() {
        println!("No cards loaded (run `remcards init` to bootstrap).");
        return Ok(());
    }
    println!(
        "{:<24} {:<10} {:<7} {:<7} {:<6} WORKFLOWS",
        "ID", "KIND", "TIER", "TOKENS", "SLICES"
    );
    for card in loaded.merged.cards.values() {
        let wfs: Vec<String> = card.workflows().into_iter().map(|w| w.name).collect();
        println!(
            "{:<24} {:<10} {:<7} {:<7} {:<6} {}",
            card.id,
            card.kind.as_str(),
            card.tier.as_str(),
            estimate_tokens(&card.body),
            card.slices.len(),
            if wfs.is_empty() {
                "-".to_string()
            } else {
                wfs.join(",")
            }
        );
    }
    Ok(())
}

fn cmd_doctor(cwd: &Path, refresh: bool) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let loaded = load_merged_deck(&repo_root).map_err(|e| e.to_string())?;
    let mut issues = 0usize;
    let mut stale_ids = Vec::new();

    for card in loaded.merged.cards.values() {
        let tok = estimate_tokens(&card.body);
        if tok > CARD_SOFT_WARN_TOKENS {
            println!(
                "WARN  [{}] body is {}t (soft cap {}t)",
                card.id, tok, CARD_SOFT_WARN_TOKENS
            );
            issues += 1;
        }
        if let AnchorStatus::Drifted(drifts) = verify_card_anchors(card, &repo_root) {
            stale_ids.push((card.id.clone(), card.tier));
            for d in drifts {
                println!("STALE [{}] {}", card.id, d.reason);
                issues += 1;
            }
        }
        for s in &card.slices {
            if !repo_root.join(&s.path).exists() {
                println!(
                    "MISS  [{}] slice target '{}' does not exist",
                    card.id, s.path
                );
                issues += 1;
            }
        }
    }

    if refresh && !stale_ids.is_empty() {
        for tier in [DeckTier::Repo, DeckTier::Local, DeckTier::Global] {
            let ids_in_tier: Vec<String> = stale_ids
                .iter()
                .filter(|(_, t)| *t == tier)
                .map(|(id, _)| id.clone())
                .collect();
            if ids_in_tier.is_empty() {
                continue;
            }
            let target = loaded.paths.path_for_tier(tier);
            if let Ok(Some(mut deck)) = load_single_deck(target, tier) {
                for id in ids_in_tier {
                    if let Some(card) = deck.cards.get_mut(&id) {
                        let warns = refresh_card_anchors(card, &repo_root);
                        if warns.is_empty() {
                            println!("FIXED [{id}] refreshed anchors in {}", target.display());
                        } else {
                            println!("WARN  [{id}] {}", warns.join("; "));
                        }
                    }
                }
                write_deck_atomic(target, &deck).map_err(|e| e.to_string())?;
            }
        }
    }

    if issues == 0 {
        println!(
            "Doctor OK: {} card(s) verified fresh and within budget.",
            loaded.merged.cards.len()
        );
    } else {
        println!("Doctor found {issues} issue(s).");
    }
    Ok(())
}

fn cmd_stats(cwd: &Path, as_json: bool) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let stats = compute_stats(&repo_root);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&stats).map_err(|e| e.to_string())?
        );
        return Ok(());
    }

    let direct_saved = stats.dedup_tokens_saved + stats.distill_tokens_saved;
    let total_turns = stats.total_injections + stats.zero_match_turns + stats.dedup_skips;
    let avg_per_turn = if total_turns > 0 {
        stats.total_tokens_injected as f64 / total_turns as f64
    } else {
        0.0
    };
    let roi_str = if stats.total_tokens_injected > 0 {
        format!(
            "{:.1}x direct ROI",
            direct_saved as f64 / stats.total_tokens_injected as f64
        )
    } else {
        "n/a".to_string()
    };

    println!(
        "=== remcards local ROI ledger ({}) ===",
        repo_root.display()
    );
    println!(
        "  Net direct savings:  {} tokens saved vs. {} injected ({roi_str})",
        direct_saved, stats.total_tokens_injected
    );
    println!(
        "  Avg hook overhead:   {avg_per_turn:.1} tokens/turn across {total_turns} evaluations ({} zero-token turns)",
        stats.zero_match_turns
    );
    println!("  ---");
    println!(
        "  Injections:          {} ({} tokens total; {} cold-map hits)",
        stats.total_injections, stats.total_tokens_injected, stats.cold_map_injections
    );
    println!(
        "  KV Dedup skips:      {} (~{} tokens saved)",
        stats.dedup_skips, stats.dedup_tokens_saved
    );
    println!(
        "  Distilled runs:      {} ({} raw -> {} distilled, {} tokens saved)",
        stats.distill_runs,
        stats.distill_raw_tokens,
        stats.distill_output_tokens,
        stats.distill_tokens_saved
    );
    println!("  Guard blocks:        {}", stats.guard_blocks);
    println!(
        "  Stale suppressions:  {} (0 stale lies injected)",
        stats.stale_suppressions
    );
    println!("  Compaction resumes:  {}", stats.compaction_recoveries);
    println!("  Redundant reads:     {}", stats.redundant_reads);
    println!(
        "  MCP calls:           {} recall, {} save",
        stats.recall_calls, stats.save_calls
    );
    Ok(())
}

fn cmd_prune(cwd: &Path, apply: bool) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let loaded = load_merged_deck(&repo_root).map_err(|e| e.to_string())?;
    let stats = compute_stats(&repo_root);
    let mut flagged = Vec::new();

    for card in loaded.merged.cards.values() {
        let drifted = !verify_card_anchors(card, &repo_root).is_fresh();
        let high_stale = stats
            .per_card
            .get(&card.id)
            .is_some_and(|cs| cs.stale_suppressions >= 2);
        if drifted || high_stale {
            flagged.push((
                card.id.clone(),
                card.tier,
                if drifted {
                    "drifted anchor"
                } else {
                    "repeatedly stale"
                },
            ));
        }
    }

    if flagged.is_empty() {
        println!("Prune: deck is lean — 0 dead-weight or stale cards found.");
        return Ok(());
    }

    for (id, tier, reason) in &flagged {
        println!("PRUNE [{}] ({}) — {}", id, tier.as_str(), reason);
    }

    if apply {
        let local_path = &loaded.paths.local_deck;
        if let Ok(Some(mut local_deck)) = load_single_deck(local_path, DeckTier::Local) {
            let mut removed = 0usize;
            for (id, tier, _) in &flagged {
                if *tier == DeckTier::Local && local_deck.cards.remove(id).is_some() {
                    removed += 1;
                }
            }
            if removed > 0 {
                write_deck_atomic(local_path, &local_deck).map_err(|e| e.to_string())?;
                println!(
                    "Removed {removed} stale card(s) from .remcards.local.deck (committed .remcards.deck left untouched for manual review)."
                );
            }
        }
    } else {
        println!("(Dry run — pass `--apply` to remove flagged local cards.)");
    }
    Ok(())
}

fn cmd_inbox(cwd: &Path) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let cands = read_candidates(&repo_root);
    if cands.is_empty() {
        println!("Inbox empty: no friction/prior-violation candidates captured yet.");
        return Ok(());
    }
    for c in cands.iter().rev().take(15) {
        println!("[{}] ({}) {}", c.id, c.kind, c.summary);
        println!("  when: {}", c.suggested_trigger);
        for line in c.suggested_body.lines() {
            println!("  {line}");
        }
    }
    Ok(())
}

fn cmd_promote(cwd: &Path, id: &str) -> Result<(), String> {
    let repo_root = find_repo_root(cwd);
    let paths = DeckPaths::for_repo(&repo_root);
    let mut local_deck = load_single_deck(&paths.local_deck, DeckTier::Local)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "no .remcards.local.deck found".to_string())?;

    let mut card = local_deck
        .cards
        .remove(id)
        .ok_or_else(|| format!("card '{id}' not found in .remcards.local.deck"))?;
    card.tier = DeckTier::Repo;

    let mut repo_deck = load_single_deck(&paths.repo_deck, DeckTier::Repo)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    repo_deck.insert(card);

    write_deck_atomic(&paths.repo_deck, &repo_deck).map_err(|e| e.to_string())?;
    write_deck_atomic(&paths.local_deck, &local_deck).map_err(|e| e.to_string())?;

    println!("Promoted card '{id}' from .remcards.local.deck -> .remcards.deck");
    Ok(())
}
