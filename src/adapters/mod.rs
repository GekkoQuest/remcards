pub mod antigravity;
pub mod auto_distill;
pub mod claude_code;
pub mod codex;
pub mod gemini_cli;
pub mod subagent_brief;

use globset::Glob;
use regex::Regex;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

use crate::anchor::{compute_content_hash, verify_card_anchors};
use crate::deck::{
    ALWAYS_SESSION_START_CAP, DeckTier, GuardAction, GuardMatcher, estimate_tokens, find_repo_root,
    load_merged_deck, write_deck_atomic,
};
use crate::hydrate::callers::is_searchable_source;
use crate::hydrate::{SymbolKind, extract_symbols, hydrate_card_slices};
use crate::router::{
    RouteQuery, route_deck,
    scorer::{normalize_workspace_path, render_card_capsule},
};
use crate::scanner::{merge_scanned_into_deck, scan_repo};
use crate::state::{
    CandidateObservation, MetricEvent, PendingSignals, SessionState, WorkingSet, append_candidate,
    append_metric, compute_roi_multipliers, looks_like_user_correction, now_unix_millis,
    now_unix_secs, record_active_workspace,
};

#[derive(Debug, Clone)]
pub enum HookEvent {
    SessionStart {
        conversation_id: String,
        cwd: PathBuf,
    },
    PreInvocation {
        conversation_id: String,
        cwd: PathBuf,
        last_user_input: String,
        invocation_num: usize,
        initial_num_steps: usize,
    },
    PreToolUse {
        conversation_id: String,
        cwd: PathBuf,
        tool_name: String,
        args: Value,
    },
    PostToolUse {
        conversation_id: String,
        cwd: PathBuf,
        tool_name: String,
        args: Value,
        error: Option<String>,
    },
    Stop {
        conversation_id: String,
        cwd: PathBuf,
        continuation_active: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolDecisionKind {
    Allow,
    Deny,
    Ask,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    InjectSystemMessage(String),
    ToolDecision {
        decision: ToolDecisionKind,
        reason: Option<String>,
    },
    NoOp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallScope {
    Workspace,
    Global,
}

#[derive(Debug, Clone)]
pub struct InstallReport {
    pub adapter: String,
    pub target_dir: PathBuf,
    pub files_written: Vec<PathBuf>,
}

pub trait HarnessAdapter {
    fn name(&self) -> &'static str;
    fn parse_hook(&self, event_hint: &str, raw_json: &str) -> Result<HookEvent, String>;
    fn format_response(&self, event: &HookEvent, outcome: &HookOutcome) -> Result<String, String>;
    fn install(
        &self,
        scope: InstallScope,
        workspace_root: &Path,
        bin_path: &Path,
    ) -> Result<InstallReport, String>;
}

pub fn stage_global_binary(src: &Path) -> PathBuf {
    let bin_dir = crate::deck::layer::remcards_home_dir().join("bin");
    let exe_name = if cfg!(windows) {
        "remcards.exe"
    } else {
        "remcards"
    };
    let dst = bin_dir.join(exe_name);
    if fs::canonicalize(src).ok() == fs::canonicalize(&dst).ok() {
        return dst;
    }
    if fs::create_dir_all(&bin_dir).is_err() {
        return src.to_path_buf();
    }
    if dst.exists() {
        let old = bin_dir.join(format!("{exe_name}.old"));
        let _ = fs::remove_file(&old);
        let _ = fs::rename(&dst, &old);
    }
    if fs::copy(src, &dst).is_ok() {
        dst
    } else {
        src.to_path_buf()
    }
}

pub fn quote_cmd_path(path: &Path) -> (String, String) {
    let bin_str = path.to_string_lossy().to_string();
    let quoted = if bin_str.contains(' ') {
        format!("\"{bin_str}\"")
    } else {
        bin_str.clone()
    };
    (bin_str, quoted)
}

/// Non-destructively merges a remcards hook entry into `root["hooks"][event_name]` (removing any prior remcards hook).
pub fn upsert_hook_group(root: &mut Value, event_name: &str, new_group: Value) {
    if !root.is_object() {
        *root = serde_json::json!({});
    }
    let hooks_obj = root
        .as_object_mut()
        .unwrap()
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}));
    if !hooks_obj.is_object() {
        *hooks_obj = serde_json::json!({});
    }
    let arr = hooks_obj
        .as_object_mut()
        .unwrap()
        .entry(event_name)
        .or_insert_with(|| serde_json::json!([]));
    if !arr.is_array() {
        *arr = serde_json::json!([]);
    }
    let list = arr.as_array_mut().unwrap();
    list.retain(|entry| !is_remcards_hook_entry(entry));
    list.push(new_group);
}

fn is_remcards_hook_entry(entry: &Value) -> bool {
    if let Some(cmd) = entry.get("command").and_then(|v| v.as_str())
        && cmd.contains("remcards")
        && cmd.contains(" hook ")
    {
        return true;
    }
    if let Some(sub) = entry.get("hooks").and_then(|v| v.as_array()) {
        return sub.iter().any(|h| {
            h.get("command")
                .and_then(|v| v.as_str())
                .is_some_and(|c| c.contains("remcards") && c.contains(" hook "))
        });
    }
    false
}

/// Non-destructively merges `mcpServers.remcards` into an existing JSON config file.
pub fn upsert_mcp_server_json(path: &Path, bin_str: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut root: Value = if path.exists() {
        let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
        serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({}))
    } else {
        serde_json::json!({})
    };
    if !root.is_object() {
        root = serde_json::json!({});
    }
    let servers = root
        .as_object_mut()
        .unwrap()
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}));
    if !servers.is_object() {
        *servers = serde_json::json!({});
    }
    servers.as_object_mut().unwrap().insert(
        "remcards".to_string(),
        serde_json::json!({
            "command": bin_str,
            "args": ["mcp"]
        }),
    );
    fs::write(path, serde_json::to_string_pretty(&root).unwrap()).map_err(|e| e.to_string())
}

pub fn load_or_init_json(path: &Path) -> Value {
    if path.exists()
        && let Ok(raw) = fs::read_to_string(path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && val.is_object()
    {
        return val;
    }
    serde_json::json!({})
}

/// Shared harness-agnostic lifecycle engine executed by all adapters.
pub fn execute_hook_event(event: &HookEvent) -> HookOutcome {
    match event {
        HookEvent::SessionStart {
            conversation_id,
            cwd,
        } => handle_session_start(conversation_id, cwd),
        HookEvent::PreInvocation {
            conversation_id,
            cwd,
            last_user_input,
            invocation_num: _,
            initial_num_steps,
        } => handle_pre_invocation(conversation_id, cwd, last_user_input, *initial_num_steps),
        HookEvent::PreToolUse {
            conversation_id,
            cwd,
            tool_name,
            args,
        } => handle_pre_tool_use(conversation_id, cwd, tool_name, args),
        HookEvent::PostToolUse {
            conversation_id,
            cwd,
            tool_name,
            args,
            error,
        } => handle_post_tool_use(conversation_id, cwd, tool_name, args, error.as_deref()),
        HookEvent::Stop {
            conversation_id,
            cwd,
            continuation_active: _,
        } => handle_stop(conversation_id, cwd),
    }
}

fn handle_session_start(conversation_id: &str, cwd: &Path) -> HookOutcome {
    let repo_root = find_repo_root(cwd);
    record_active_workspace(&repo_root);
    let mut loaded = match load_merged_deck(&repo_root) {
        Ok(l) => l,
        Err(_) => return HookOutcome::NoOp,
    };

    // Cold-start zero-LLM auto-bootstrap into gitignored `.remcards.local.deck`
    if !loaded.has_repo_or_local {
        let report = scan_repo(&repo_root, DeckTier::Local);
        if !report.generated.is_empty() {
            let mut local_deck = crate::deck::Deck::default();
            merge_scanned_into_deck(&mut local_deck, report.generated);
            let _ = write_deck_atomic(&loaded.paths.local_deck, &local_deck);
            if let Ok(reloaded) = load_merged_deck(&repo_root) {
                loaded = reloaded;
            }
        }
    }

    let mut session = SessionState::load(&repo_root, conversation_id);
    let mut blocks = Vec::new();
    let mut used_always = 0usize;

    // Only inject `always` cards strictly capped at ALWAYS_SESSION_START_CAP (80 tokens)
    for card in loaded.merged.cards.values() {
        if !card.triggers.always {
            continue;
        }
        if !verify_card_anchors(card, &repo_root).is_fresh() {
            append_metric(
                &repo_root,
                &MetricEvent::StaleSuppress {
                    ts: now_unix_secs(),
                    card_id: card.id.clone(),
                },
            );
            continue;
        }
        let slices = hydrate_card_slices(card, &repo_root, 40);
        let rendered = render_card_capsule(card, &slices);
        let cost = estimate_tokens(&rendered);
        if used_always + cost <= ALWAYS_SESSION_START_CAP {
            let hash = compute_content_hash(&rendered);
            session.injected_cards.insert(card.id.clone(), hash);
            session.tokens_injected_session += cost;
            used_always += cost;
            blocks.push(rendered);
            append_metric(
                &repo_root,
                &MetricEvent::Inject {
                    ts: now_unix_secs(),
                    card_id: card.id.clone(),
                    tokens: cost,
                    live_slices: !slices.is_empty(),
                    cold_map: false,
                },
            );
        }
    }

    // Resume Working-Set Card only for genuine command/build failures or disproved dead-ends
    // (never stale read_file "file does not exist" misses from prior sessions).
    let mut ws = WorkingSet::load(&repo_root);
    ws.refresh_git_dirty(&repo_root);
    let has_real_failure = ws
        .last_failure
        .as_deref()
        .is_some_and(|f| !f.to_ascii_lowercase().contains("file does not exist"));
    if ws.is_fresh_for_resume(12 * 3600)
        && (has_real_failure || !ws.disproved.is_empty())
        && let Some(capsule) = ws.render_capsule("resumed")
    {
        let t = estimate_tokens(&capsule);
        session.tokens_injected_session += t;
        blocks.push(capsule);
    }

    session.save(&repo_root);

    if blocks.is_empty() {
        HookOutcome::NoOp
    } else {
        HookOutcome::InjectSystemMessage(blocks.join("\n\n"))
    }
}

fn handle_pre_invocation(
    conversation_id: &str,
    cwd: &Path,
    last_user_input: &str,
    initial_num_steps: usize,
) -> HookOutcome {
    let repo_root = find_repo_root(cwd);
    record_active_workspace(&repo_root);
    let loaded = match load_merged_deck(&repo_root) {
        Ok(l) => l,
        Err(_) => return HookOutcome::NoOp,
    };

    let mut session = SessionState::load(&repo_root, conversation_id);
    let compacted = session.check_compaction(initial_num_steps);

    let input_hash = if last_user_input.trim().is_empty() {
        None
    } else {
        Some(compute_content_hash(last_user_input.trim()))
    };
    let is_new_prompt = input_hash.is_some() && input_hash != session.last_user_input_hash;

    if is_new_prompt {
        session.last_user_input_hash = input_hash;
        if looks_like_user_correction(last_user_input) {
            session.correction_active = true;
        }
    }

    // Fast-path exit (0 tokens!) when nothing changed and no pending signals exist
    if !is_new_prompt
        && !compacted
        && !session.needs_working_set_reinject
        && session.pending_signals.is_empty()
    {
        session.save(&repo_root);
        return HookOutcome::NoOp;
    }

    let mut extra_blocks: Vec<String> = Vec::new();
    let mut reserved_tokens = 0usize;

    // Compaction immunity: re-inject compact Working-Set Card after context compaction
    if compacted || session.needs_working_set_reinject {
        let mut ws = WorkingSet::load(&repo_root);
        ws.refresh_git_dirty(&repo_root);
        for d in &session.disproved {
            if !ws.disproved.contains(d) {
                ws.disproved.push(d.clone());
            }
        }
        if let Some(capsule) = ws.render_capsule("compacted") {
            let tok = estimate_tokens(&capsule);
            reserved_tokens += tok;
            extra_blocks.push(capsule);
            append_metric(
                &repo_root,
                &MetricEvent::CompactionRecover {
                    ts: now_unix_secs(),
                    tokens: tok,
                },
            );
        }
        session.needs_working_set_reinject = false;
    }

    // Flush any queued warn notes from PreToolUse
    for note in session.pending_signals.notes.drain(..) {
        reserved_tokens += estimate_tokens(&note);
        extra_blocks.push(note);
    }

    let remaining_session = loaded
        .merged
        .session_budget
        .saturating_sub(session.tokens_injected_session)
        .saturating_sub(reserved_tokens);
    let turn_budget = loaded.merged.turn_budget.saturating_sub(reserved_tokens);

    let query = RouteQuery {
        prompt: if is_new_prompt || compacted {
            Some(last_user_input.to_string())
        } else {
            None
        },
        paths: std::mem::take(&mut session.pending_signals.paths),
        commands: std::mem::take(&mut session.pending_signals.commands),
        errors: std::mem::take(&mut session.pending_signals.errors),
        already_injected: session.injected_cards.clone(),
        turn_budget,
        session_remaining_budget: remaining_session,
        roi_multipliers: compute_roi_multipliers(&repo_root, &loaded.merged),
        enable_cold_map: is_new_prompt,
        ..RouteQuery::default()
    };

    let result = route_deck(&loaded.merged, &repo_root, &query);
    let ts = now_unix_secs();

    for sel in &result.selected {
        session
            .injected_cards
            .insert(sel.card_id.clone(), sel.rendered_hash.clone());
        append_metric(
            &repo_root,
            &MetricEvent::Inject {
                ts,
                card_id: sel.card_id.clone(),
                tokens: sel.tokens,
                live_slices: sel.has_live_slices,
                cold_map: false,
            },
        );
    }
    if let Some(cm) = &result.cold_map {
        session.injected_cards.insert(
            "__live_map__".to_string(),
            compute_content_hash(&cm.rendered),
        );
        append_metric(
            &repo_root,
            &MetricEvent::Inject {
                ts,
                card_id: "__live_map__".to_string(),
                tokens: cm.tokens,
                live_slices: true,
                cold_map: true,
            },
        );
    }
    for skipped_id in &result.dedup_skipped {
        let est = loaded
            .merged
            .cards
            .get(skipped_id)
            .map(|c| estimate_tokens(&c.body))
            .unwrap_or(50);
        append_metric(
            &repo_root,
            &MetricEvent::DedupSkip {
                ts,
                card_id: skipped_id.clone(),
                saved_tokens: est,
            },
        );
    }
    for stale_id in &result.stale_suppressed {
        append_metric(
            &repo_root,
            &MetricEvent::StaleSuppress {
                ts,
                card_id: stale_id.clone(),
            },
        );
    }

    if !result.rendered_payload.is_empty() {
        extra_blocks.push(result.rendered_payload);
    }

    if extra_blocks.is_empty() {
        append_metric(&repo_root, &MetricEvent::ZeroMatch { ts });
        session.save(&repo_root);
        return HookOutcome::NoOp;
    }

    let final_payload = extra_blocks.join("\n\n");
    session.tokens_injected_session += estimate_tokens(&final_payload);
    session.save(&repo_root);
    HookOutcome::InjectSystemMessage(final_payload)
}

fn handle_pre_tool_use(
    conversation_id: &str,
    cwd: &Path,
    tool_name: &str,
    args: &Value,
) -> HookOutcome {
    let repo_root = find_repo_root(cwd);
    record_active_workspace(&repo_root);
    let loaded = match load_merged_deck(&repo_root) {
        Ok(l) => l,
        Err(_) => {
            return HookOutcome::ToolDecision {
                decision: ToolDecisionKind::Allow,
                reason: None,
            };
        }
    };

    let cmd = extract_command_arg(args);
    let raw_path = extract_path_arg(args);
    let rel_path = raw_path
        .as_deref()
        .map(|p| normalize_workspace_path(p, &repo_root));

    let mut session = SessionState::load(&repo_root, conversation_id);

    // 1. Evaluate opt-in `guard:` rules ONLY on trusted tiers (Repo/Global) with fresh anchors
    for card in loaded.merged.cards.values() {
        let Some(guard) = &card.guard else {
            continue;
        };
        if !card.is_guard_trusted() {
            continue;
        }
        let matched = match &guard.matcher {
            GuardMatcher::Cmd(pat) => cmd
                .as_deref()
                .and_then(|c| Regex::new(pat).ok().map(|re| re.is_match(c)))
                .unwrap_or(false),
            GuardMatcher::Paths(globs) => rel_path.as_deref().is_some_and(|rp| {
                globs.iter().any(|g| {
                    Glob::new(g)
                        .ok()
                        .map(|gl| gl.compile_matcher().is_match(rp))
                        .unwrap_or(false)
                })
            }),
        };
        if !matched {
            continue;
        }
        if !verify_card_anchors(card, &repo_root).is_fresh() {
            continue;
        }

        let target = cmd
            .clone()
            .or_else(|| rel_path.clone())
            .unwrap_or_else(|| tool_name.to_string());

        match guard.action {
            GuardAction::Deny => {
                append_metric(
                    &repo_root,
                    &MetricEvent::GuardBlock {
                        ts: now_unix_secs(),
                        card_id: card.id.clone(),
                        target,
                    },
                );
                session.save(&repo_root);
                return HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Deny,
                    reason: Some(format!("[rem:{}] {}", card.id, guard.reason)),
                };
            }
            GuardAction::Ask => {
                session.save(&repo_root);
                return HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Ask,
                    reason: Some(format!("[rem:{}] {}", card.id, guard.reason)),
                };
            }
            GuardAction::Warn => {
                PendingSignals::push_unique(
                    &mut session.pending_signals.notes,
                    format!("[rem:warn {}] {}", card.id, guard.reason),
                );
            }
        }
    }

    // 2. Track read ledger + suppress double-outlining files already sliced via rem_recall.
    // Queue a 1-time compact symbol outline ONLY on unranged full reads of very large (>600L) files.
    if tool_name.eq_ignore_ascii_case("call_mcp_tool")
        && args
            .get("ToolName")
            .and_then(|v| v.as_str())
            .is_some_and(|t| t.trim_matches('"') == "rem_recall")
        && let Some(recalled_path) = args
            .get("Arguments")
            .and_then(|v| v.get("path"))
            .and_then(|v| v.as_str())
    {
        let base_p = recalled_path
            .split("::")
            .next()
            .unwrap_or(recalled_path)
            .replace("+callers", "");
        let norm = normalize_workspace_path(base_p.trim(), &repo_root);
        if !norm.is_empty() {
            session.outlined_files.insert(norm);
        }
    }

    let is_internal_state = rel_path
        .as_deref()
        .is_some_and(|p| p.contains("/.remcards/state/") || p.starts_with(".remcards/state/"));
    if !is_internal_state
        && is_read_tool(tool_name)
        && let Some(rp) = &rel_path
    {
        let full = repo_root.join(rp);
        if let Ok(content) = fs::read_to_string(&full) {
            let fhash = compute_content_hash(&content);
            let total_lines = content.lines().count();
            let start_arg = extract_usize_arg(args, &["StartLine", "start_line", "offset"]);
            let end_arg = extract_usize_arg(args, &["EndLine", "end_line", "limit"]);
            let has_explicit_range = start_arg.is_some() || end_arg.is_some();
            let start = start_arg.unwrap_or(1);
            let end = end_arg.unwrap_or_else(|| total_lines.max(1));
            if session.record_read(rp, &fhash, (start, end)) {
                append_metric(
                    &repo_root,
                    &MetricEvent::RedundantRead {
                        ts: now_unix_secs(),
                        path: rp.clone(),
                    },
                );
            }

            // Queue a 1-time compact symbol outline ONLY on unranged reads of very large (>600L) source files
            // (never spam ranged StartLine/EndLine reads or files already recalled via rem_recall).
            if !has_explicit_range
                && total_lines > 600
                && is_searchable_source(&full)
                && !session.outlined_files.contains(rp)
            {
                let all_syms = extract_symbols(&full, &content);
                // Filter out stray `const` globals and module/section decls — show actual functions/types
                let structural: Vec<_> = all_syms
                    .iter()
                    .filter(|s| !matches!(s.kind, SymbolKind::Const | SymbolKind::Section))
                    .collect();
                if !structural.is_empty() {
                    let mut note_lines = vec![
                        format!("[rem:file-outline | {total_lines}L]"),
                        format!("@ {rp}"),
                    ];
                    let mut used =
                        estimate_tokens(&note_lines[0]) + estimate_tokens(&note_lines[1]);
                    for sym in structural.into_iter().take(16) {
                        let line =
                            format!("  L{}-{} {}", sym.start_line, sym.end_line, sym.signature);
                        let c = estimate_tokens(&line);
                        if used + c > 160 {
                            break;
                        }
                        note_lines.push(line);
                        used += c;
                    }
                    if note_lines.len() > 2 {
                        session.outlined_files.insert(rp.clone());
                        PendingSignals::push_unique(
                            &mut session.pending_signals.notes,
                            note_lines.join("\n"),
                        );
                    }
                }
            }
        }
    }

    // 3. Queue path/command signals for the next PreInvocation
    if !is_internal_state && let Some(rp) = rel_path {
        PendingSignals::push_unique(&mut session.pending_signals.paths, rp);
    }
    if let Some(c) = cmd {
        PendingSignals::push_unique(&mut session.pending_signals.commands, c);
    }

    session.save(&repo_root);
    HookOutcome::ToolDecision {
        decision: ToolDecisionKind::Allow,
        reason: None,
    }
}

fn handle_post_tool_use(
    conversation_id: &str,
    cwd: &Path,
    tool_name: &str,
    args: &Value,
    error: Option<&str>,
) -> HookOutcome {
    let repo_root = find_repo_root(cwd);
    let mut session = SessionState::load(&repo_root, conversation_id);

    let cmd = extract_command_arg(args);
    let raw_path = extract_path_arg(args);
    let rel_path = raw_path
        .as_deref()
        .map(|p| normalize_workspace_path(p, &repo_root));

    let target = cmd
        .clone()
        .or_else(|| rel_path.clone())
        .unwrap_or_else(|| tool_name.to_string());

    if let Some(err_text) = error.filter(|e| !e.trim().is_empty()) {
        session.record_error(tool_name, &target, err_text);
        PendingSignals::push_unique(
            &mut session.pending_signals.errors,
            err_text.chars().take(300).collect(),
        );
        // Persist WorkingSet.last_failure ONLY for shell/build/test command failures,
        // never exploratory read_file "file does not exist" errors.
        if cmd.is_some() {
            let mut ws = WorkingSet::load(&repo_root);
            ws.last_failure = Some(format!(
                "`{}` -> {}",
                target.chars().take(60).collect::<String>(),
                err_text
                    .lines()
                    .next()
                    .unwrap_or(err_text)
                    .chars()
                    .take(100)
                    .collect::<String>()
            ));
            ws.save(&repo_root);
        }
    } else {
        // Tool succeeded — check for deterministic friction resolution (failed cmd -> fixed cmd)
        if let Some(ok_cmd) = &cmd {
            let now_ms = now_unix_millis();
            let recent_fail = session.recent_errors.iter().rev().find(|e| {
                e.tool == tool_name
                    && e.target != *ok_cmd
                    && now_ms.saturating_sub(e.ts_ms) <= 300_000
            });
            if let Some(prev) = recent_fail {
                let cand = CandidateObservation {
                    id: format!("fix-{}", now_unix_secs()),
                    ts: now_unix_secs(),
                    kind: "cmd_fix".to_string(),
                    summary: format!("Failed `{}` -> succeeded with `{}`", prev.target, ok_cmd),
                    suggested_trigger: format!(
                        "cmd=\"^{}\"",
                        regex::escape(
                            prev.target
                                .split_whitespace()
                                .next()
                                .unwrap_or(&prev.target)
                        )
                    ),
                    suggested_body: format!(
                        "X Do NOT run `{}` (failed: {}).\n> fix: {}",
                        prev.target,
                        prev.error.lines().next().unwrap_or(&prev.error),
                        ok_cmd
                    ),
                };
                append_candidate(&repo_root, &cand);
                session.disproved.push(format!(
                    "`{}` failed ({})",
                    prev.target,
                    prev.error.lines().next().unwrap_or("")
                ));
            }
            // Clear working-set failure if a test/build command succeeded
            let low = ok_cmd.to_ascii_lowercase();
            if low.contains("test") || low.contains("build") || low.contains("check") {
                let mut ws = WorkingSet::load(&repo_root);
                ws.last_failure = None;
                ws.save(&repo_root);
            }
        }

        // Capture empirical user-correction candidate if this turn followed a user correction
        if session.correction_active && (is_edit_tool(tool_name) || cmd.is_some()) {
            let cand = CandidateObservation {
                id: format!("corr-{}", now_unix_secs()),
                ts: now_unix_secs(),
                kind: "user_correction".to_string(),
                summary: format!("User-corrected action on `{target}` via {tool_name}"),
                suggested_trigger: rel_path
                    .as_ref()
                    .map(|p| format!("paths=\"{p}\""))
                    .unwrap_or_else(|| "ask=\"workflow\"".to_string()),
                suggested_body: format!("! Verified pattern after user correction on `{target}`."),
            };
            append_candidate(&repo_root, &cand);
            session.correction_active = false;
        }
    }

    session.save(&repo_root);
    HookOutcome::NoOp
}

fn handle_stop(conversation_id: &str, cwd: &Path) -> HookOutcome {
    let repo_root = find_repo_root(cwd);
    let session = SessionState::load(&repo_root, conversation_id);
    let mut ws = WorkingSet::load(&repo_root);
    ws.refresh_git_dirty(&repo_root);
    for d in &session.disproved {
        if !ws.disproved.contains(d) {
            if ws.disproved.len() >= 4 {
                ws.disproved.remove(0);
            }
            ws.disproved.push(d.clone());
        }
    }
    ws.save(&repo_root);
    HookOutcome::NoOp
}

fn extract_command_arg(args: &Value) -> Option<String> {
    for key in ["CommandLine", "commandLine", "command", "cmd"] {
        if let Some(s) = args.get(key).and_then(|v| v.as_str())
            && !s.trim().is_empty()
        {
            return Some(s.trim().to_string());
        }
    }
    None
}

fn extract_path_arg(args: &Value) -> Option<String> {
    for key in [
        "Path",
        "path",
        "file_path",
        "filePath",
        "TargetFile",
        "AbsolutePath",
    ] {
        if let Some(s) = args.get(key).and_then(|v| v.as_str())
            && !s.trim().is_empty()
        {
            return Some(s.trim().to_string());
        }
    }
    None
}

fn extract_usize_arg(args: &Value, keys: &[&str]) -> Option<usize> {
    for key in keys {
        if let Some(n) = args.get(*key).and_then(|v| v.as_u64()) {
            return Some(n as usize);
        }
    }
    None
}

fn is_read_tool(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low == "read_file" || low == "view_file" || low == "read"
}

fn is_edit_tool(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.contains("edit") || low.contains("write") || low.contains("replace")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn large_file_read_queues_one_time_outline_only_on_unranged_reads() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();

        let mut big = String::new();
        big.push_str("pub const NOISE_CONST: f32 = 1.0;\n");
        for i in 0..620 {
            big.push_str(&format!("// filler line {i}\n"));
        }
        big.push_str("pub fn render_frame(dt: f32) -> bool {\n    dt > 0.0\n}\n");
        let file = repo.join("src/pipeline.rs");
        fs::write(&file, big).unwrap();

        let conv = "test-large-outline-v2";
        // 1. Targeted ranged read must NOT spam a file-outline hook!
        let _ = execute_hook_event(&HookEvent::PreToolUse {
            conversation_id: conv.into(),
            cwd: repo.to_path_buf(),
            tool_name: "read_file".into(),
            args: json!({"Path": file.to_string_lossy(), "StartLine": 1, "EndLine": 100}),
        });
        let ranged_out = execute_hook_event(&HookEvent::PreInvocation {
            conversation_id: conv.into(),
            cwd: repo.to_path_buf(),
            last_user_input: String::new(),
            invocation_num: 2,
            initial_num_steps: 3,
        });
        assert_eq!(ranged_out, HookOutcome::NoOp);

        // 2. Unranged full read of >600L file queues a 1-time structural outline (skipping const noise)
        let _ = execute_hook_event(&HookEvent::PreToolUse {
            conversation_id: conv.into(),
            cwd: repo.to_path_buf(),
            tool_name: "read_file".into(),
            args: json!({"Path": file.to_string_lossy()}),
        });
        let out1 = execute_hook_event(&HookEvent::PreInvocation {
            conversation_id: conv.into(),
            cwd: repo.to_path_buf(),
            last_user_input: String::new(),
            invocation_num: 3,
            initial_num_steps: 5,
        });
        match out1 {
            HookOutcome::InjectSystemMessage(msg) => {
                assert!(msg.contains("[rem:file-outline |"), "got: {msg}");
                assert!(msg.contains("render_frame"), "got: {msg}");
                assert!(!msg.contains("NOISE_CONST"), "must skip const noise: {msg}");
            }
            other => panic!("expected InjectSystemMessage outline, got {other:?}"),
        }

        // 3. Second unranged read of the same file must NOT repeat the outline
        let _ = execute_hook_event(&HookEvent::PreToolUse {
            conversation_id: conv.into(),
            cwd: repo.to_path_buf(),
            tool_name: "read_file".into(),
            args: json!({"Path": file.to_string_lossy()}),
        });
        let out2 = execute_hook_event(&HookEvent::PreInvocation {
            conversation_id: conv.into(),
            cwd: repo.to_path_buf(),
            last_user_input: String::new(),
            invocation_num: 4,
            initial_num_steps: 7,
        });
        assert_eq!(out2, HookOutcome::NoOp);
    }
}
