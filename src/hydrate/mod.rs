pub mod callers;
pub mod cold_map;
pub mod symbols;

use std::fs;
use std::path::Path;

use crate::deck::{Card, SliceSpec, estimate_tokens};
pub use callers::{CallerSites, CallerTarget, find_callers, find_callers_batch};
pub use cold_map::{ColdMapMode, ColdMapResult, extract_code_tokens, synthesize_cold_map};
pub use symbols::{
    Lang, SymbolKind, SymbolSpan, detect_lang, extract_symbol_source, extract_symbols,
};

#[derive(Debug, Clone)]
pub struct HydratedSlice {
    pub path: String,
    pub rendered: String,
    pub missing: bool,
}

/// Compiles a single `slice:` directive live from the current files on disk.
pub fn hydrate_slice(spec: &SliceSpec, repo_root: &Path, max_symbols: usize) -> HydratedSlice {
    let full_path = repo_root.join(&spec.path);
    let Ok(content) = fs::read_to_string(&full_path) else {
        return HydratedSlice {
            path: spec.path.clone(),
            rendered: format!("@ {} [missing]", spec.path),
            missing: true,
        };
    };

    let all_syms = extract_symbols(&full_path, &content);
    let selected: Vec<&SymbolSpan> = if spec.symbols.is_empty() {
        // Prefer public/exported symbols first, then fill remaining slots up to max_symbols
        // with file-local symbols (e.g. C++ anonymous-namespace helpers or Rust/Go binary fns).
        let mut chosen: Vec<&SymbolSpan> = all_syms
            .iter()
            .filter(|s| s.is_public)
            .take(max_symbols)
            .collect();
        if chosen.len() < max_symbols {
            for sym in &all_syms {
                if !sym.is_public {
                    chosen.push(sym);
                    if chosen.len() >= max_symbols {
                        break;
                    }
                }
            }
            chosen.sort_by_key(|s| s.start_line);
        }
        chosen
    } else {
        let mut out = Vec::new();
        for wanted in &spec.symbols {
            let w_low = wanted.to_ascii_lowercase();
            for sym in &all_syms {
                let name_matches = sym.name == *wanted
                    || sym.name.to_ascii_lowercase() == w_low
                    || sym
                        .name
                        .rsplit('.')
                        .next()
                        .is_some_and(|leaf| leaf.eq_ignore_ascii_case(wanted));
                if name_matches
                    && !out
                        .iter()
                        .any(|s: &&SymbolSpan| s.start_line == sym.start_line)
                {
                    out.push(sym);
                }
            }
        }
        out.into_iter().take(max_symbols).collect()
    };

    let mut lines = Vec::new();
    lines.push(format!("@ {}", spec.path));
    if selected.is_empty() {
        let total_lines = content.lines().count();
        if spec.symbols.is_empty() {
            lines.push(format!("  L1-{total_lines} (no top-level symbols parsed)"));
        } else {
            lines.push(format!(
                "  (symbols not found: {})",
                spec.symbols.join(", ")
            ));
        }
    } else {
        for sym in &selected {
            lines.push(format!(
                "  L{}-{} {}",
                sym.start_line, sym.end_line, sym.signature
            ));
        }
    }

    if spec.include_callers {
        let mut caller_targets: Vec<&SymbolSpan> = selected
            .iter()
            .copied()
            .filter(|s| matches!(s.kind, SymbolKind::Fn | SymbolKind::Method))
            .take(2)
            .collect();
        if caller_targets.is_empty() {
            caller_targets = selected.iter().copied().take(2).collect();
        }
        let batch_reqs: Vec<CallerTarget<'_>> = caller_targets
            .iter()
            .map(|sym| CallerTarget {
                symbol: sym.name.rsplit('.').next().unwrap_or(&sym.name),
                exclude_def: Some((&spec.path, sym.start_line, sym.end_line)),
            })
            .collect();
        let batch_sites = find_callers_batch(repo_root, &batch_reqs, 6);
        for (req, sites) in batch_reqs.iter().zip(batch_sites.iter()) {
            if !sites.is_empty() {
                lines.push(format!(
                    "@ callers({}): {}",
                    req.symbol,
                    sites.format_compact()
                ));
            }
        }
    }

    HydratedSlice {
        path: spec.path.clone(),
        rendered: lines.join("\n"),
        missing: false,
    }
}

/// Hydrates all `@` slices attached to a card, keeping output compact within `slice_budget`.
pub fn hydrate_card_slices(card: &Card, repo_root: &Path, slice_budget: usize) -> String {
    if card.slices.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    let mut used = 0usize;

    for spec in &card.slices {
        let max_syms = if spec.symbols.is_empty() { 6 } else { 10 };
        let hydrated = hydrate_slice(spec, repo_root, max_syms);
        let cost = estimate_tokens(&hydrated.rendered);
        if used + cost <= slice_budget || parts.is_empty() {
            parts.push(hydrated.rendered);
            used += cost;
        }
    }
    parts.join("\n")
}
