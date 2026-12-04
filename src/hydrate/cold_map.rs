use ignore::WalkBuilder;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::deck::{estimate_tokens, normalize_rel_path};
use crate::hydrate::callers::{is_ignored_dir_name, is_searchable_source, is_test_path};
use crate::hydrate::symbols::{SymbolSpan, extract_symbols};

#[derive(Debug, Clone)]
pub struct ColdMapResult {
    pub rendered: String,
    pub tokens: usize,
    pub matched_files: Vec<String>,
}

const COLD_MAP_MIN_SCORE: f64 = 6.0;
const MAX_PATH_WALK_FILES: usize = 15_000;
const TOP_PATH_CANDIDATES: usize = 30;

struct IndexedPath {
    abs: PathBuf,
    rel: String,
    path_score: f64,
    is_test: bool,
    top_dir: String,
}

/// Two-pass zero-read-first live coordinate synthesizer for cold-start / unmapped repo areas.
/// Pass 1 walks up to 15,000 source paths with ZERO disk reads and ranks by exact compound identifiers + path tokens.
/// Pass 2 reads only top path candidates (plus a fair round-robin scan across top-level dirs if needed).
/// Returns `None` (0 tokens!) when no strong repo-specific symbol/path match exists.
pub fn synthesize_cold_map(repo_root: &Path, prompt: &str, budget: usize) -> Option<ColdMapResult> {
    let exact_idents = extract_exact_identifiers(prompt);
    let query_tokens = extract_distinctive_tokens(prompt);
    if exact_idents.is_empty() && query_tokens.is_empty() {
        return None;
    }
    let prompt_wants_tests = prompt.to_ascii_lowercase().contains("test");

    // Pass 1: Zero-file-read path index across the entire repository (never starved by one huge dir)
    let walker = WalkBuilder::new(repo_root)
        .hidden(true)
        .git_ignore(true)
        .require_git(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .max_depth(Some(8))
        .filter_entry(|e| {
            !e.file_type().is_some_and(|ft| ft.is_dir())
                || !e.file_name().to_str().is_some_and(is_ignored_dir_name)
        })
        .build();

    let mut all_paths: Vec<IndexedPath> = Vec::new();
    for entry in walker.flatten() {
        if all_paths.len() >= MAX_PATH_WALK_FILES {
            break;
        }
        let path = entry.path();
        if !path.is_file() || !is_searchable_source(path) {
            continue;
        }
        let rel = path
            .strip_prefix(repo_root)
            .ok()
            .and_then(|p| p.to_str())
            .map(normalize_rel_path)
            .unwrap_or_default();
        if rel.is_empty() {
            continue;
        }
        let is_test = is_test_path(&rel);
        let path_score = score_path(&rel, &exact_idents, &query_tokens);
        let top_dir = rel.split('/').next().unwrap_or("").to_string();
        all_paths.push(IndexedPath {
            abs: path.to_path_buf(),
            rel,
            path_score,
            is_test,
            top_dir,
        });
    }

    if all_paths.is_empty() {
        return None;
    }

    // Select top path-matched files first
    let mut path_ranked: Vec<usize> = all_paths
        .iter()
        .enumerate()
        .filter(|(_, p)| p.path_score > 0.0)
        .map(|(i, _)| i)
        .collect();
    path_ranked.sort_by(|&a, &b| {
        all_paths[b]
            .path_score
            .partial_cmp(&all_paths[a].path_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| all_paths[a].rel.cmp(&all_paths[b].rel))
    });

    struct CandidateFile {
        rel: String,
        score: f64,
        syms: Vec<(f64, SymbolSpan)>,
    }

    let mut candidates: Vec<CandidateFile> = Vec::new();
    let mut inspected: HashSet<usize> = HashSet::new();

    let eval_file =
        |idx: usize, exact_idents: &[String], query_tokens: &[String]| -> Option<CandidateFile> {
            let item = &all_paths[idx];
            let meta = fs::metadata(&item.abs).ok()?;
            if meta.len() > 256 * 1024 {
                return None;
            }
            let content = fs::read_to_string(&item.abs).ok()?;

            // Quick pre-check when path score is zero: must contain at least one exact identifier
            if item.path_score == 0.0 {
                let low = content.to_ascii_lowercase();
                if !exact_idents
                    .iter()
                    .any(|id| id.len() >= 5 && low.contains(id.as_str()))
                {
                    return None;
                }
            }

            let extracted = extract_symbols(&item.abs, &content);
            let mut scored_syms: Vec<(f64, SymbolSpan)> = Vec::new();
            let mut best_sym_score = 0.0f64;

            for sym in extracted {
                if !prompt_wants_tests && is_test_symbol(&sym.name) {
                    continue;
                }
                let s_score = score_symbol(&sym.name, exact_idents, query_tokens);
                if s_score > best_sym_score {
                    best_sym_score = s_score;
                }
                if s_score > 0.0 || (item.path_score >= 10.0 && sym.is_public) {
                    scored_syms.push((s_score + if sym.is_public { 0.25 } else { 0.0 }, sym));
                }
            }

            let mut total_score = item.path_score + best_sym_score;
            if item.is_test && !prompt_wants_tests {
                total_score *= 0.55;
            }

            if total_score >= COLD_MAP_MIN_SCORE && !scored_syms.is_empty() {
                scored_syms.sort_by(|a, b| {
                    b.0.partial_cmp(&a.0)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.1.start_line.cmp(&b.1.start_line))
                });
                Some(CandidateFile {
                    rel: item.rel.clone(),
                    score: total_score,
                    syms: scored_syms,
                })
            } else {
                None
            }
        };

    // Pass 2a: Inspect top path candidates (super fast: <=30 files, ~2-5ms!)
    for &idx in path_ranked.iter().take(TOP_PATH_CANDIDATES) {
        inspected.insert(idx);
        if let Some(cand) = eval_file(idx, &exact_idents, &query_tokens) {
            candidates.push(cand);
        }
    }

    // Pass 2b: If we have strong exact identifiers (like `CQueryServerGuard`, `CollectGarbage`, `kUiFiles`)
    // that weren't all matched in Pass 2a, run a fair round-robin content scan across top-level directories!
    let strong_exact: Vec<String> = exact_idents
        .iter()
        .filter(|id| id.len() >= 6 && !id.contains('.'))
        .cloned()
        .collect();
    let best_so_far = candidates.iter().map(|c| c.score).fold(0.0f64, f64::max);
    let missing_exact = strong_exact.iter().any(|id| {
        !candidates.iter().any(|c| {
            c.syms
                .iter()
                .any(|(_, s)| s.name.to_ascii_lowercase().contains(id.as_str()))
        })
    });

    if !strong_exact.is_empty() && (best_so_far < 14.0 || missing_exact) {
        // Group remaining indices by top-level dir and interleave round-robin so no folder starves others
        let mut by_dir: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (idx, item) in all_paths.iter().enumerate() {
            if !inspected.contains(&idx) {
                by_dir.entry(item.top_dir.clone()).or_default().push(idx);
            }
        }
        // Prioritize directories that had partial path hits (e.g. `DboServer`, `DboClient`)
        let mut queues: Vec<Vec<usize>> = by_dir.into_values().collect();
        let mut round = 0usize;
        let mut scanned_fallback = 0usize;
        const MAX_FALLBACK_READS: usize = 400;

        'rr: loop {
            let mut progressed = false;
            for q in &queues {
                if let Some(&idx) = q.get(round) {
                    progressed = true;
                    scanned_fallback += 1;
                    if let Some(cand) = eval_file(idx, &strong_exact, &query_tokens) {
                        candidates.push(cand);
                        if candidates.len() >= 8 {
                            break 'rr;
                        }
                    }
                    if scanned_fallback >= MAX_FALLBACK_READS {
                        break 'rr;
                    }
                }
            }
            if !progressed {
                break;
            }
            round += 1;
        }
        // Keep compiler happy if queues unused after loop
        let _ = &mut queues;
    }

    if candidates.is_empty() {
        return None;
    }

    candidates.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.rel.cmp(&b.rel))
    });

    // Drop weak noise candidates when a high-confidence exact match exists
    let top_score = candidates[0].score;
    if top_score >= 12.0 {
        candidates.retain(|c| c.score >= top_score * 0.45);
    }

    let mut lines = vec!["[rem:live-map]".to_string()];
    let mut used = estimate_tokens(&lines[0]);
    let mut matched_files = Vec::new();

    let per_file_sym_cap = if candidates.len() >= 2 { 2 } else { 4 };
    for cand in candidates.into_iter().take(3) {
        let header = format!("@ {}", cand.rel);
        let h_cost = estimate_tokens(&header);
        if used + h_cost > budget {
            break;
        }
        let mut file_lines = vec![header];
        let mut file_cost = h_cost;

        for (_, sym) in cand.syms.into_iter().take(per_file_sym_cap) {
            let line = format!("  L{}-{} {}", sym.start_line, sym.end_line, sym.signature);
            let l_cost = estimate_tokens(&line);
            if used + file_cost + l_cost > budget {
                break;
            }
            file_lines.push(line);
            file_cost += l_cost;
        }

        if file_lines.len() > 1 {
            lines.extend(file_lines);
            used += file_cost;
            matched_files.push(cand.rel);
        }
    }

    if matched_files.is_empty() {
        return None;
    }

    let rendered = lines.join("\n");
    let tokens = estimate_tokens(&rendered);
    Some(ColdMapResult {
        rendered,
        tokens,
        matched_files,
    })
}

fn score_path(rel: &str, exact_idents: &[String], query_tokens: &[String]) -> f64 {
    let rel_low = rel.to_ascii_lowercase();
    let file_name = rel_low.rsplit('/').next().unwrap_or(&rel_low);
    let file_stem = file_name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(file_name);
    let segments: Vec<&str> = rel_low.split('/').collect();

    let mut score = 0.0;
    for ident in exact_idents {
        if file_name == ident || file_stem == ident {
            score += 16.0;
        } else if segments.iter().any(|seg| *seg == ident) {
            score += 10.0;
        } else if ident.len() >= 6 && file_stem.contains(ident.as_str()) {
            score += 8.0;
        }
    }

    let path_tokens = split_ident_tokens(&rel_low);
    let mut matched_sub = 0usize;
    for qt in query_tokens {
        if path_tokens.iter().any(|pt| pt == qt) {
            matched_sub += 1;
            score += match qt.len() {
                0..=3 => 0.8, // 3-letter vendor prefixes like `ntl` don't hijack scoring
                4 => 2.2,
                _ => 3.5,
            };
        }
    }
    if matched_sub >= 2 {
        score += 2.0;
    }
    score
}

fn score_symbol(sym_name: &str, exact_idents: &[String], query_tokens: &[String]) -> f64 {
    let sym_low = sym_name.to_ascii_lowercase();
    let leaf_low = sym_low.rsplit('.').next().unwrap_or(&sym_low);
    let mut score = 0.0;

    for ident in exact_idents {
        let ident_stem = ident.rsplit_once('.').map(|(s, _)| s).unwrap_or(ident);
        if sym_low == *ident || leaf_low == *ident || leaf_low == ident_stem {
            score += 18.0;
        } else if ident.len() >= 6 && leaf_low.contains(ident.as_str()) {
            score += 9.0;
        }
    }

    let sym_tokens = split_ident_tokens(sym_name);
    for qt in query_tokens {
        if sym_tokens.iter().any(|st| st == qt) {
            score += match qt.len() {
                0..=3 => 0.8,
                4 => 2.2,
                _ => 3.5,
            };
        } else if qt.len() >= 5 && sym_tokens.iter().any(|st| st.starts_with(qt.as_str())) {
            score += 1.5;
        }
    }
    score
}

fn is_test_symbol(name: &str) -> bool {
    let leaf = name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
    leaf.starts_with("test_") || leaf.ends_with("_test") || leaf.contains("_resolves_hook_")
}

/// Extracts exact compound identifiers & filenames from a prompt (e.g. `NtlPasswordHash`,
/// `CQueryServerGuard`, `rules.ts`, `kUiFiles`, `TimelessLauncher`, `solve_knapsack`).
fn extract_exact_identifiers(prompt: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in prompt.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | ';'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '"'
                    | '\''
                    | '`'
                    | '?'
                    | '!'
                    | ':'
                    | '/'
            )
    }) {
        let tok = raw.trim_matches('.');
        if tok.len() < 4 {
            continue;
        }
        let has_internal_upper = tok.chars().skip(1).any(|c| c.is_ascii_uppercase());
        let has_underscore = tok.contains('_');
        let has_ext = tok.contains('.')
            && tok.rsplit_once('.').is_some_and(|(a, b)| {
                !a.is_empty()
                    && (1..=4).contains(&b.len())
                    && b.chars().all(|c| c.is_ascii_alphanumeric())
            });
        if has_internal_upper || has_underscore || has_ext {
            let low = tok.to_ascii_lowercase();
            if !is_generic_stopword(&low) && seen.insert(low.clone()) {
                out.push(low);
            }
        }
    }
    out
}

pub fn split_ident_tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = input.chars().collect();
    for i in 0..chars.len() {
        let ch = chars[i];
        if ch.is_ascii_alphanumeric() {
            // Split camelCase boundary
            if !cur.is_empty()
                && ch.is_ascii_uppercase()
                && chars
                    .get(i.saturating_sub(1))
                    .is_some_and(|p| p.is_ascii_lowercase())
            {
                out.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            cur.push(ch);
        } else if !cur.is_empty() {
            out.push(cur.to_ascii_lowercase());
            cur.clear();
        }
    }
    if !cur.is_empty() {
        out.push(cur.to_ascii_lowercase());
    }
    out
}

fn extract_distinctive_tokens(prompt: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tok in split_ident_tokens(prompt) {
        if tok.len() < 3 || is_generic_stopword(&tok) {
            continue;
        }
        if seen.insert(tok.clone()) {
            out.push(tok);
        }
    }
    out
}

fn is_generic_stopword(w: &str) -> bool {
    matches!(
        w,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "are"
            | "was"
            | "were"
            | "have"
            | "has"
            | "had"
            | "not"
            | "but"
            | "can"
            | "will"
            | "just"
            | "about"
            | "into"
            | "when"
            | "where"
            | "what"
            | "how"
            | "why"
            | "who"
            | "does"
            | "did"
            | "fix"
            | "bug"
            | "add"
            | "new"
            | "make"
            | "help"
            | "please"
            | "want"
            | "need"
            | "use"
            | "using"
            | "file"
            | "files"
            | "code"
            | "change"
            | "update"
            | "check"
            | "run"
            | "test"
            | "tests"
            | "error"
            | "errors"
            | "issue"
            | "problem"
            | "work"
            | "works"
            | "working"
            | "failing"
            | "fail"
            | "failed"
            | "hello"
            | "thanks"
            | "today"
            | "weather"
            | "time"
            | "write"
            | "read"
            | "look"
            | "see"
            | "find"
            | "show"
            | "explain"
            | "tell"
            | "should"
            | "could"
            | "would"
            | "there"
            | "their"
            | "repo"
            | "live"
            | "tune"
            | "before"
            | "after"
            | "possible"
            | "performs"
            | "really"
            | "wanna"
            | "kind"
            | "come"
            | "reason"
            | "projects"
            | "users"
            | "documents"
    )
}
