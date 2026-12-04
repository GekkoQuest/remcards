use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::deck::{estimate_tokens, find_repo_root, load_merged_deck, normalize_rel_path};
use crate::hydrate::callers::is_searchable_source;
use crate::hydrate::{ColdMapMode, SymbolKind, SymbolSpan, extract_code_tokens, extract_symbols};
use crate::router::{RouteQuery, route_deck};

pub const SUBAGENT_BRIEF_BUDGET: usize = 350;
const DECK_CARDS_SUB_BUDGET: usize = 130;
const LARGE_FILE_MIN_LINES: usize = 150;
const MAX_CITED_FILES: usize = 3;

/// Builds a strictly budgeted (`<= 350` tokens) `[rem:subagent-brief]` block to append to an
/// Antigravity `invoke_subagent` Prompt via `PreToolUse` `overwrite.Prompt`.
///
/// Why: Antigravity does not run lifecycle hooks inside subagents, and built-in `research`
/// subagents have MCP tools stripped. Pre-hydrating explicitly cited large files and matching
/// repo deck cards on Turn 1 eliminates sequential 800-line file dumps without modifying the
/// subagent's sandbox or tool permissions.
///
/// Opt out anytime with `REMCARDS_NO_SUBAGENT_BRIEF=1`.
pub fn build_subagent_brief(cwd: &Path, tool_name: &str, args: &Value) -> Option<String> {
    if std::env::var("REMCARDS_NO_SUBAGENT_BRIEF").ok().as_deref() == Some("1") {
        return None;
    }
    if !tool_name.eq_ignore_ascii_case("invoke_subagent") {
        return None;
    }
    let type_name = args
        .get("TypeName")
        .or_else(|| args.get("type_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(type_name.as_str(), "browser" | "image-generator") {
        return None;
    }

    let prompt = args
        .get("Prompt")
        .or_else(|| args.get("prompt"))
        .and_then(|v| v.as_str())?;
    if prompt.trim().is_empty() || prompt.contains("[rem:subagent-brief]") {
        return None;
    }

    let repo_root = find_repo_root(cwd);
    let cited_files = extract_existing_repo_files(prompt, &repo_root);
    let code_tokens = extract_code_tokens(prompt);

    let mut sections: Vec<String> = Vec::new();
    let header = "[rem:subagent-brief]".to_string();
    let mut used = estimate_tokens(&header);

    // 1. Include matching authored repo deck cards (invariants `!` / traps `X`) when cited paths/tokens match
    if (!cited_files.is_empty() || !code_tokens.is_empty())
        && let Ok(loaded) = load_merged_deck(&repo_root)
        && !loaded.merged.cards.is_empty()
    {
        let mut already = std::collections::HashMap::new();
        if !cited_files.is_empty() {
            // Skip generic top-level repo-layout card when explicit target files are already cited
            if let Some(layout) = loaded.merged.cards.get("repo-layout") {
                let slices = crate::hydrate::hydrate_card_slices(layout, &repo_root, 80);
                let rendered = crate::router::scorer::render_card_capsule(layout, &slices);
                already.insert(
                    "repo-layout".to_string(),
                    crate::anchor::compute_content_hash(&rendered),
                );
            }
        }
        let rq = RouteQuery {
            prompt: Some(prompt.to_string()),
            paths: cited_files.clone(),
            already_injected: already,
            turn_budget: DECK_CARDS_SUB_BUDGET,
            session_remaining_budget: DECK_CARDS_SUB_BUDGET,
            enable_cold_map: false,
            cold_map_mode: ColdMapMode::StrictCodeTokens,
            ..RouteQuery::default()
        };
        let res = route_deck(&loaded.merged, &repo_root, &rq);
        if !res.rendered_payload.is_empty() {
            let cost = estimate_tokens(&res.rendered_payload);
            if used + cost <= SUBAGENT_BRIEF_BUDGET - 40 {
                sections.push(res.rendered_payload);
                used += cost;
            }
        }
    }

    // 2. Hydrate live `@` symbol outlines for up to 3 explicitly cited large source files,
    // prioritizing symbols explicitly named in the subagent's prompt!
    let mut hydrated_any_file = false;
    for rel in cited_files.iter().take(MAX_CITED_FILES) {
        let abs = repo_root.join(rel);
        if !is_searchable_source(&abs) {
            continue;
        }
        let Ok(meta) = fs::metadata(&abs) else {
            continue;
        };
        if meta.len() > 2 * 1024 * 1024 {
            continue;
        }
        let Ok(content) = fs::read_to_string(&abs) else {
            continue;
        };
        let line_count = content.lines().count();
        if line_count < LARGE_FILE_MIN_LINES {
            continue;
        }
        let all_syms = extract_symbols(&abs, &content);
        if all_syms.is_empty() {
            continue;
        }

        let picked = pick_subagent_symbols(&all_syms, &code_tokens, 6);
        if picked.is_empty() {
            continue;
        }

        let file_header = format!("@ {rel} ({line_count}L)");
        let h_cost = estimate_tokens(&file_header);
        if used + h_cost + 24 > SUBAGENT_BRIEF_BUDGET {
            break;
        }
        let mut lines = vec![file_header];
        let mut block_cost = h_cost;
        for sym in picked {
            let l = format!("  L{}-{} {}", sym.start_line, sym.end_line, sym.signature);
            let c = estimate_tokens(&l);
            if used + block_cost + c + 24 > SUBAGENT_BRIEF_BUDGET {
                break;
            }
            lines.push(l);
            block_cost += c;
        }
        if lines.len() > 1 {
            sections.push(lines.join("\n"));
            used += block_cost;
            hydrated_any_file = true;
        }
    }

    // 3. Guidance footer
    if type_name == "self" {
        let note = "! remcards MCP active: use rem_recall(path=...) for symbol line maps before reading large files and rem_run for builds/tests.";
        let c = estimate_tokens(note);
        if used + c <= SUBAGENT_BRIEF_BUDGET {
            sections.push(note.to_string());
        }
    } else if hydrated_any_file {
        let note = "! Jump directly to cited @ line ranges with read_file StartLine/EndLine instead of sequential full-file scans.";
        let c = estimate_tokens(note);
        if used + c <= SUBAGENT_BRIEF_BUDGET {
            sections.push(note.to_string());
        }
    }

    if sections.is_empty() {
        return None;
    }

    Some(format!("{header}\n{}", sections.join("\n")))
}

/// Extracts existing relative repository file paths explicitly mentioned in a prompt
/// (handling Windows 8.3/verbatim paths, macOS `/var`->`/private/var` symlinks, and repo-relative paths).
pub fn extract_existing_repo_files(prompt: &str, repo_root: &Path) -> Vec<String> {
    let norm_abs = |p: &Path| -> String {
        let s = p.to_string_lossy().replace('\\', "/");
        s.strip_prefix("//?/")
            .or_else(|| s.strip_prefix("\\\\?\\"))
            .unwrap_or(&s)
            .trim_end_matches('/')
            .to_string()
    };
    let root_canon = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let root_norm = norm_abs(&root_canon);
    let root_low = root_norm.to_ascii_lowercase();
    let raw_root_norm = norm_abs(repo_root);
    let raw_root_low = raw_root_norm.to_ascii_lowercase();

    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for raw in prompt.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '"' | '\'' | '`')
    }) {
        let cleaned = raw
            .trim_matches(|c: char| matches!(c, '.' | ':' | '*'))
            .replace('\\', "/");
        if cleaned.len() < 4 || cleaned.starts_with("http://") || cleaned.starts_with("https://") {
            continue;
        }
        // Strip trailing `:line` suffix if present (preserving Windows drive prefix like `C:/`)
        let candidate = strip_line_suffix(&cleaned);
        if !candidate.contains('/') {
            continue;
        }

        let is_abs =
            candidate.starts_with('/') || (candidate.len() >= 2 && candidate.as_bytes()[1] == b':');
        let rel = if is_abs {
            let cand_path = Path::new(candidate);
            let cand_norm = fs::canonicalize(cand_path)
                .map(|c| norm_abs(&c))
                .unwrap_or_else(|_| candidate.to_string());
            let cand_low = cand_norm.to_ascii_lowercase();
            if cand_low.starts_with(&format!("{root_low}/")) {
                normalize_rel_path(&cand_norm[root_norm.len() + 1..])
            } else if cand_low.starts_with(&format!("{raw_root_low}/")) {
                normalize_rel_path(&cand_norm[raw_root_norm.len() + 1..])
            } else {
                continue;
            }
        } else {
            normalize_rel_path(candidate)
        };

        if rel.is_empty() || rel.contains("..") {
            continue;
        }
        if repo_root.join(&rel).is_file() && seen.insert(rel.clone()) {
            out.push(rel);
        }
    }
    out
}

fn strip_line_suffix(s: &str) -> &str {
    // Only strip `:digits` after the last `/` so Windows `C:/...` is preserved
    let after_slash = s.rfind('/').map(|i| i + 1).unwrap_or(0);
    if let Some(rel_colon) = s[after_slash..].find(':') {
        let idx = after_slash + rel_colon;
        let tail = &s[idx + 1..];
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit() || c == ':') {
            return &s[..idx];
        }
    }
    s
}

fn pick_subagent_symbols<'a>(
    all_syms: &'a [SymbolSpan],
    code_tokens: &[String],
    limit: usize,
) -> Vec<&'a SymbolSpan> {
    let mut picked: Vec<&'a SymbolSpan> = Vec::new();
    let mut seen_lines = HashSet::new();

    // 1. Prioritize symbols explicitly referenced by name in the prompt
    if !code_tokens.is_empty() {
        for sym in all_syms {
            let sym_low = sym.name.to_ascii_lowercase();
            let leaf = sym_low.rsplit('.').next().unwrap_or(&sym_low);
            let matched = code_tokens
                .iter()
                .any(|t| t == &sym_low || t == leaf || (t.len() >= 6 && leaf.contains(t.as_str())));
            if matched && seen_lines.insert(sym.start_line) {
                picked.push(sym);
                if picked.len() >= limit {
                    break;
                }
            }
        }
    }

    // 2. Fill remaining slots with public functions/methods/classes/structs first (skipping stray consts)
    let is_structural =
        |s: &&SymbolSpan| !matches!(s.kind, SymbolKind::Const | SymbolKind::Section);
    if picked.len() < limit {
        for sym in all_syms.iter().filter(|s| s.is_public && is_structural(s)) {
            if seen_lines.insert(sym.start_line) {
                picked.push(sym);
                if picked.len() >= limit {
                    break;
                }
            }
        }
    }
    if picked.len() < limit {
        for sym in all_syms.iter().filter(is_structural) {
            if seen_lines.insert(sym.start_line) {
                picked.push(sym);
                if picked.len() >= limit {
                    break;
                }
            }
        }
    }
    if picked.len() < limit {
        for sym in all_syms {
            if seen_lines.insert(sym.start_line) {
                picked.push(sym);
                if picked.len() >= limit {
                    break;
                }
            }
        }
    }

    picked.sort_by_key(|s| s.start_line);
    picked
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn enriches_research_prompt_with_live_slices_under_budget() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("DboClient/Lib/NtlEngine")).unwrap();

        let mut big_cpp = String::new();
        for i in 0..170 {
            big_cpp.push_str(&format!("// comment line {i}\n"));
        }
        big_cpp.push_str(
            "void NtlPipeline_ApplyPreset(int preset)\n{\n    int x = preset;\n}\n\n\
             int NtlPipeline_Init(void)\n{\n    return 1;\n}\n",
        );
        let cpp_path = repo.join("DboClient/Lib/NtlEngine/NtlRenderPipelineD3D11.cpp");
        fs::write(&cpp_path, big_cpp).unwrap();

        let prompt = format!(
            "Audit GPU performance in {} focusing on `NtlPipeline_ApplyPreset`.",
            cpp_path.display()
        );
        let brief = build_subagent_brief(
            repo,
            "invoke_subagent",
            &json!({"TypeName": "research", "Prompt": prompt}),
        )
        .expect("expected subagent brief for cited large file");

        assert!(brief.contains("[rem:subagent-brief]"));
        assert!(brief.contains("DboClient/Lib/NtlEngine/NtlRenderPipelineD3D11.cpp"));
        assert!(brief.contains("NtlPipeline_ApplyPreset"));
        assert!(
            estimate_tokens(&brief) <= SUBAGENT_BRIEF_BUDGET,
            "brief exceeded budget: {}t",
            estimate_tokens(&brief)
        );

        // Non-code browser subagent must never be touched
        assert!(
            build_subagent_brief(
                repo,
                "invoke_subagent",
                &json!({"TypeName": "browser", "Prompt": prompt}),
            )
            .is_none()
        );
    }
}
