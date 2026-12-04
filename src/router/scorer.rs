use globset::Glob;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

use crate::anchor::{AnchorStatus, verify_card_anchors};
use crate::deck::{Card, Deck, estimate_tokens, normalize_rel_path, tokens::COLD_MAP_BUDGET};
use crate::hydrate::{ColdMapMode, ColdMapResult, hydrate_card_slices, synthesize_cold_map};
use crate::router::bm25::Bm25Index;
use crate::router::knapsack::{KnapsackItem, solve_knapsack};

pub const DEFAULT_MIN_SCORE: f64 = 3.0;

#[derive(Debug, Clone)]
pub struct RouteQuery {
    pub prompt: Option<String>,
    pub paths: Vec<String>,
    pub commands: Vec<String>,
    pub errors: Vec<String>,
    /// Card ID -> rendered content hash already in current KV trajectory prefix.
    pub already_injected: HashMap<String, String>,
    pub turn_budget: usize,
    pub session_remaining_budget: usize,
    /// Optional bounded local ROI multipliers per card ID (`0.75..=1.25`).
    pub roi_multipliers: HashMap<String, f64>,
    pub min_threshold: f64,
    pub enable_cold_map: bool,
    pub cold_map_mode: ColdMapMode,
}

impl Default for RouteQuery {
    fn default() -> Self {
        Self {
            prompt: None,
            paths: Vec::new(),
            commands: Vec::new(),
            errors: Vec::new(),
            already_injected: HashMap::new(),
            turn_budget: 300,
            session_remaining_budget: 1500,
            roi_multipliers: HashMap::new(),
            min_threshold: DEFAULT_MIN_SCORE,
            enable_cold_map: true,
            cold_map_mode: ColdMapMode::StrictCodeTokens,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreDiagnostic {
    pub card_id: String,
    pub score: f64,
    pub reasons: Vec<String>,
    pub tokens: usize,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct SelectedCard {
    pub card_id: String,
    pub score: f64,
    pub reasons: Vec<String>,
    pub rendered: String,
    pub rendered_hash: String,
    pub tokens: usize,
    pub has_live_slices: bool,
}

#[derive(Debug, Clone)]
pub struct RouteResult {
    pub selected: Vec<SelectedCard>,
    pub stale_hints: Vec<String>,
    pub cold_map: Option<ColdMapResult>,
    pub dedup_skipped: Vec<String>,
    pub stale_suppressed: Vec<String>,
    pub rendered_payload: String,
    pub total_tokens: usize,
    pub diagnostics: Vec<ScoreDiagnostic>,
}

pub fn route_deck(deck: &Deck, repo_root: &Path, query: &RouteQuery) -> RouteResult {
    let effective_budget = query.turn_budget.min(query.session_remaining_budget);
    let bm25 = Bm25Index::build(deck.cards.values());

    let norm_paths: Vec<String> = query
        .paths
        .iter()
        .map(|p| normalize_workspace_path(p, repo_root))
        .collect();

    struct Candidate {
        card_id: String,
        score: f64,
        reasons: Vec<String>,
        rendered: String,
        rendered_hash: String,
        tokens: usize,
        has_live_slices: bool,
        has_structural_hit: bool,
    }

    let mut candidates: Vec<Candidate> = Vec::new();
    let mut stale_hints: Vec<String> = Vec::new();
    let mut dedup_skipped: Vec<String> = Vec::new();
    let mut stale_suppressed: Vec<String> = Vec::new();
    let mut diagnostics: Vec<ScoreDiagnostic> = Vec::new();
    let mut any_deck_match = false;

    for card in deck.cards.values() {
        let (raw_score, reasons) = score_card(card, query, &norm_paths, &bm25);
        if raw_score < query.min_threshold {
            continue;
        }
        any_deck_match = true;

        let roi = query
            .roi_multipliers
            .get(&card.id)
            .copied()
            .unwrap_or(1.0)
            .clamp(0.75, 1.25);
        let final_score = raw_score * card.priority.weight() * roi;

        // Lazy anchor verification ONLY for cards clearing the relevance threshold
        match verify_card_anchors(card, repo_root) {
            AnchorStatus::Drifted(drifts) => {
                stale_suppressed.push(card.id.clone());
                diagnostics.push(ScoreDiagnostic {
                    card_id: card.id.clone(),
                    score: final_score,
                    reasons: reasons.clone(),
                    tokens: 0,
                    status: format!("stale-suppressed ({})", drifts[0].reason),
                });

                // Emit a 1-line verify/refresh hint ONLY when the agent directly touches the drifted anchor file
                let touched_drifted = drifts.iter().any(|d| {
                    let ap = normalize_rel_path(d.anchor.path());
                    norm_paths
                        .iter()
                        .any(|tp| *tp == ap || tp.ends_with(&format!("/{ap}")))
                });
                if touched_drifted {
                    let hint = format!(
                        "[rem:stale {}] {} — verify against current code and update via rem_save.",
                        card.id, drifts[0].reason
                    );
                    stale_hints.push(hint);
                }
                continue;
            }
            AnchorStatus::Fresh => {}
        }

        // Hydrate live `@` coordinate slices before knapsack budgeting so token costs are exact
        let slice_budget = (effective_budget / 2).clamp(80, 180);
        let hydrated_slices = hydrate_card_slices(card, repo_root, slice_budget);
        let has_live_slices = !hydrated_slices.is_empty();
        let rendered = render_card_capsule(card, &hydrated_slices);
        let rendered_hash = crate::anchor::compute_content_hash(&rendered);
        let tokens = estimate_tokens(&rendered);

        // Exact KV-cache delta deduplication: skip unchanged cards already in trajectory prefix
        if query
            .already_injected
            .get(&card.id)
            .is_some_and(|prev_hash| prev_hash == &rendered_hash)
        {
            dedup_skipped.push(card.id.clone());
            diagnostics.push(ScoreDiagnostic {
                card_id: card.id.clone(),
                score: final_score,
                reasons,
                tokens,
                status: "dedup-skipped".to_string(),
            });
            continue;
        }

        diagnostics.push(ScoreDiagnostic {
            card_id: card.id.clone(),
            score: final_score,
            reasons: reasons.clone(),
            tokens,
            status: "candidate".to_string(),
        });

        let has_structural_hit = reasons
            .iter()
            .any(|r| r.starts_with("err=") || r.starts_with("cmd=") || r.starts_with("path="));
        candidates.push(Candidate {
            card_id: card.id.clone(),
            score: final_score,
            reasons,
            rendered,
            rendered_hash,
            tokens,
            has_live_slices,
            has_structural_hit,
        });
    }

    // Reserve tiny budget for stale hints (if any)
    let stale_tokens: usize = stale_hints.iter().map(|h| estimate_tokens(h)).sum();
    let knapsack_budget = effective_budget.saturating_sub(stale_tokens);

    // Sort candidates deterministically by descending score then card_id before knapsack
    candidates.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.card_id.cmp(&b.card_id))
    });

    // Relative margin gate: when a strong match exists, drop weak tangential lexical-only candidates
    if let Some(top) = candidates.first()
        && top.score >= 6.0
    {
        let floor = top.score * 0.55;
        candidates.retain(|c| c.has_structural_hit || c.score >= floor);
    }

    let ks_items: Vec<KnapsackItem> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| KnapsackItem {
            index: i,
            cost: c.tokens,
            value: (c.score * 1000.0).round() as u32,
        })
        .collect();

    let picked_indices = solve_knapsack(&ks_items, knapsack_budget);
    let mut selected: Vec<SelectedCard> = Vec::new();
    for idx in &picked_indices {
        let c = &candidates[*idx];
        for diag in &mut diagnostics {
            if diag.card_id == c.card_id && diag.status == "candidate" {
                diag.status = "selected".to_string();
            }
        }
        selected.push(SelectedCard {
            card_id: c.card_id.clone(),
            score: c.score,
            reasons: c.reasons.clone(),
            rendered: c.rendered.clone(),
            rendered_hash: c.rendered_hash.clone(),
            tokens: c.tokens,
            has_live_slices: c.has_live_slices,
        });
    }
    for diag in &mut diagnostics {
        if diag.status == "candidate" {
            diag.status = "budget-trimmed".to_string();
        }
    }

    // Cold-Start Zero-Card Live Micro-Map fallback when NO deck card matched
    let mut cold_map: Option<ColdMapResult> = None;
    if !any_deck_match
        && query.enable_cold_map
        && stale_hints.is_empty()
        && let Some(prompt) = &query.prompt
        && !prompt.trim().is_empty()
    {
        let map_budget = COLD_MAP_BUDGET.min(effective_budget);
        if map_budget >= 40
            && let Some(cm) =
                synthesize_cold_map(repo_root, prompt, map_budget, query.cold_map_mode)
        {
            let cm_hash = crate::anchor::compute_content_hash(&cm.rendered);
            let already_sent = query
                .already_injected
                .get("__live_map__")
                .is_some_and(|prev| prev == &cm_hash);
            if !already_sent {
                cold_map = Some(cm);
            }
        }
    }

    // Assemble ultra-compact final payload
    let mut blocks: Vec<String> = Vec::new();
    for s in &selected {
        blocks.push(s.rendered.clone());
    }
    if let Some(cm) = &cold_map {
        blocks.push(cm.rendered.clone());
    }
    for hint in &stale_hints {
        blocks.push(hint.clone());
    }

    let rendered_payload = blocks.join("\n\n");
    let total_tokens = if rendered_payload.is_empty() {
        0
    } else {
        estimate_tokens(&rendered_payload)
    };

    RouteResult {
        selected,
        stale_hints,
        cold_map,
        dedup_skipped,
        stale_suppressed,
        rendered_payload,
        total_tokens,
        diagnostics,
    }
}

fn score_card(
    card: &Card,
    query: &RouteQuery,
    norm_paths: &[String],
    bm25: &Bm25Index,
) -> (f64, Vec<String>) {
    let mut score = 0.0;
    let mut reasons = Vec::new();

    // 1. Error signature match (highest urgency)
    if let Some(err_pat) = &card.triggers.err
        && !query.errors.is_empty()
        && let Ok(re) = Regex::new(err_pat)
        && query.errors.iter().any(|e| re.is_match(e))
    {
        score += 10.0;
        reasons.push(format!("err=/{err_pat}/ (+10.0)"));
    }

    // 2. Command pattern match
    if let Some(cmd_pat) = &card.triggers.cmd
        && !query.commands.is_empty()
        && let Ok(re) = Regex::new(cmd_pat)
        && query.commands.iter().any(|c| re.is_match(c))
    {
        score += 8.0;
        reasons.push(format!("cmd=/{cmd_pat}/ (+8.0)"));
    }

    // 3. Path glob match (specificity-weighted)
    if !card.triggers.paths.is_empty() && !norm_paths.is_empty() {
        let mut best_path_score = 0.0f64;
        let mut best_glob = String::new();
        for pat in &card.triggers.paths {
            if let Ok(glob) = Glob::new(pat) {
                let matcher = glob.compile_matcher();
                if norm_paths.iter().any(|p| matcher.is_match(p)) {
                    let s = glob_specificity_score(pat);
                    if s > best_path_score {
                        best_path_score = s;
                        best_glob = pat.clone();
                    }
                }
            }
        }
        if best_path_score > 0.0 {
            score += best_path_score;
            reasons.push(format!("path={best_glob} (+{best_path_score:.1})"));
        }
    }

    // 4. Prompt lexical BM25+ score (also matches exact path mentions inside prompt)
    if let Some(prompt) = &query.prompt
        && !prompt.trim().is_empty()
    {
        let lex = bm25.score(&card.id, prompt);
        if lex > 0.0 {
            score += lex;
            reasons.push(format!("bm25 (+{lex:.2})"));
        }
        // Check if prompt mentions a triggered path stem directly
        for pat in &card.triggers.paths {
            let clean_pat = pat.trim_end_matches("/**").trim_end_matches("/*");
            if clean_pat.len() >= 4 && prompt.contains(clean_pat) {
                score += 4.0;
                reasons.push(format!("prompt-path={clean_pat} (+4.0)"));
                break;
            }
        }
    }

    (score, reasons)
}

fn glob_specificity_score(glob: &str) -> f64 {
    if !glob.contains('*') && !glob.contains('?') {
        8.0 // Exact literal file path
    } else {
        let segments = glob
            .split('/')
            .filter(|s| !s.is_empty() && *s != "**" && *s != "*")
            .count();
        (5.0 + (segments.min(3) as f64)).min(8.0)
    }
}

pub fn render_card_capsule(card: &Card, hydrated_slices: &str) -> String {
    let tag = if hydrated_slices.is_empty() {
        format!("[rem:{}]", card.id)
    } else {
        format!("[rem:{} | live]", card.id)
    };
    let mut parts = vec![tag];
    if !card.body.trim().is_empty() {
        parts.push(card.body.trim().to_string());
    }
    if !hydrated_slices.trim().is_empty() {
        parts.push(hydrated_slices.trim().to_string());
    }
    parts.join("\n")
}

pub fn normalize_workspace_path(raw: &str, repo_root: &Path) -> String {
    let p = Path::new(raw);
    if let Ok(rel) = p.strip_prefix(repo_root)
        && let Some(s) = rel.to_str()
    {
        return normalize_rel_path(s);
    }
    // Also check case-insensitive prefix strip on Windows
    let root_norm = normalize_rel_path(&repo_root.to_string_lossy());
    let raw_norm = normalize_rel_path(raw);
    if cfg!(windows) {
        let root_low = root_norm.to_ascii_lowercase();
        let raw_low = raw_norm.to_ascii_lowercase();
        let prefix = format!("{root_low}/");
        if raw_low.starts_with(&prefix) {
            return raw_norm[prefix.len()..].to_string();
        }
    }
    raw_norm
}
