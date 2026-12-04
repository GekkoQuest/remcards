use ignore::WalkBuilder;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use crate::anchor::compute_anchor;
use crate::deck::{
    CARD_HARD_MAX_TOKENS, Card, CardKind, CardSource, DeckTier, Priority, SliceSpec, Triggers,
    estimate_tokens, normalize_rel_path,
};
use crate::hydrate::callers::{is_ignored_dir_name, is_searchable_source};
use crate::hydrate::cold_map::split_ident_tokens;
use crate::hydrate::extract_symbols;

#[derive(Debug, Clone)]
pub struct ImportReport {
    pub source_file: String,
    pub source_tokens: usize,
    pub cards: Vec<Card>,
    pub total_card_tokens: usize,
    pub avg_card_tokens: usize,
    pub slices_attached: usize,
    pub anchors_attached: usize,
}

#[derive(Debug, Clone)]
struct MdSection {
    title: String,
    raw_lines: Vec<String>,
}

/// Deterministically converts a bloated `CLAUDE.md`, `AGENTS.md`, or `GEMINI.md` file
/// into compact, trigger-gated, live-sliced `.remcards.deck` cards (zero LLM calls).
pub fn import_markdown_doc(
    repo_root: &Path,
    doc_path: &Path,
    tier: DeckTier,
) -> Result<ImportReport, String> {
    let raw = fs::read_to_string(doc_path)
        .map_err(|e| format!("failed reading '{}': {e}", doc_path.display()))?;
    let source_tokens = estimate_tokens(&raw);
    let source_file = doc_path
        .strip_prefix(repo_root)
        .ok()
        .and_then(|p| p.to_str())
        .map(normalize_rel_path)
        .unwrap_or_else(|| doc_path.display().to_string());

    let repo_index = build_repo_file_index(repo_root);
    let sections = split_markdown_sections(&raw);

    let mut cards: Vec<Card> = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();

    for sec in sections {
        let built = convert_section_to_cards(&sec, repo_root, &repo_index, tier, &mut used_ids);
        cards.extend(built);
    }

    let total_card_tokens: usize = cards.iter().map(|c| estimate_tokens(&c.body)).sum();
    let avg_card_tokens = if cards.is_empty() {
        0
    } else {
        total_card_tokens / cards.len()
    };
    let slices_attached = cards.iter().map(|c| c.slices.len()).sum();
    let anchors_attached = cards.iter().map(|c| c.anchors.len()).sum();

    Ok(ImportReport {
        source_file,
        source_tokens,
        cards,
        total_card_tokens,
        avg_card_tokens,
        slices_attached,
        anchors_attached,
    })
}

/// Generates an ultra-compact (~55-token) pointer stub for opt-in `--stub` replacement.
pub fn render_pointer_stub(source_file: &str, card_count: usize, backup_name: &str) -> String {
    format!(
        "# Project Rules (Managed by remcards)\n\
         - Detailed workflow, subsystem invariants (`!`), traps (`X`), and live code slices (`@`) from `{source_file}` were migrated into `.remcards.deck` ({card_count} trigger-gated cards; original backed up at `{backup_name}`).\n\
         - Cards inject automatically via hooks; use `rem_recall` for targeted lookups and `rem_run` for distilled build/test output.\n"
    )
}

struct RepoFileIndex {
    /// lowercase basename -> list of normalized relative paths
    by_basename: HashMap<String, Vec<String>>,
    /// lowercase normalized relative path -> exact normalized relative path
    exact_paths: HashMap<String, String>,
    /// lowercase directory path -> exact normalized dir path
    dirs: HashMap<String, String>,
}

fn build_repo_file_index(repo_root: &Path) -> RepoFileIndex {
    let mut by_basename: HashMap<String, Vec<String>> = HashMap::new();
    let mut exact_paths: HashMap<String, String> = HashMap::new();
    let mut dirs: HashMap<String, String> = HashMap::new();

    let walker = WalkBuilder::new(repo_root)
        .hidden(true)
        .git_ignore(true)
        .require_git(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .max_depth(Some(7))
        .filter_entry(|e| {
            !e.file_type().is_some_and(|ft| ft.is_dir())
                || !e.file_name().to_str().is_some_and(is_ignored_dir_name)
        })
        .build();

    let mut count = 0usize;
    for entry in walker.flatten() {
        if count >= 15_000 {
            break;
        }
        let p = entry.path();
        let Ok(rel) = p.strip_prefix(repo_root) else {
            continue;
        };
        let Some(rel_s) = rel.to_str() else {
            continue;
        };
        let norm = normalize_rel_path(rel_s);
        if norm.is_empty() {
            continue;
        }
        if p.is_dir() {
            dirs.insert(norm.to_ascii_lowercase(), norm);
        } else if p.is_file() {
            count += 1;
            let low = norm.to_ascii_lowercase();
            if let Some(base) = low.rsplit('/').next() {
                by_basename
                    .entry(base.to_string())
                    .or_default()
                    .push(norm.clone());
            }
            exact_paths.insert(low, norm);
        }
    }

    RepoFileIndex {
        by_basename,
        exact_paths,
        dirs,
    }
}

fn split_markdown_sections(raw: &str) -> Vec<MdSection> {
    let mut sections: Vec<MdSection> = Vec::new();
    let mut cur_title = "overview".to_string();
    let mut cur_lines: Vec<String> = Vec::new();
    let mut in_code_fence = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            cur_lines.push(line.to_string());
            continue;
        }
        if !in_code_fence && let Some(h2) = trimmed.strip_prefix("## ") {
            if cur_lines.iter().any(|l| !l.trim().is_empty()) {
                sections.push(MdSection {
                    title: cur_title,
                    raw_lines: cur_lines,
                });
            }
            cur_title = h2.trim().to_string();
            cur_lines = Vec::new();
            continue;
        }
        if !in_code_fence
            && trimmed.starts_with("# ")
            && sections.is_empty()
            && cur_lines.is_empty()
        {
            // Document H1 title; keep overview concise
            continue;
        }
        cur_lines.push(line.to_string());
    }
    if cur_lines.iter().any(|l| !l.trim().is_empty()) {
        sections.push(MdSection {
            title: cur_title,
            raw_lines: cur_lines,
        });
    }

    // Sub-split any very large section (> 360 tokens) along `### ` boundaries when present
    let mut final_sections = Vec::new();
    for sec in sections {
        let joined = sec.raw_lines.join("\n");
        let has_h3 = sec.raw_lines.iter().any(|l| l.trim().starts_with("### "));
        if estimate_tokens(&joined) > 360 && has_h3 {
            let mut sub_title = sec.title.clone();
            let mut sub_lines = Vec::new();
            let mut fence = false;
            for l in sec.raw_lines {
                let t = l.trim();
                if t.starts_with("```") {
                    fence = !fence;
                }
                if !fence && let Some(h3) = t.strip_prefix("### ") {
                    if sub_lines.iter().any(|x: &String| !x.trim().is_empty()) {
                        final_sections.push(MdSection {
                            title: sub_title,
                            raw_lines: sub_lines,
                        });
                    }
                    sub_title = format!("{} - {}", sec.title, h3.trim());
                    sub_lines = Vec::new();
                    continue;
                }
                sub_lines.push(l);
            }
            if sub_lines.iter().any(|x| !x.trim().is_empty()) {
                final_sections.push(MdSection {
                    title: sub_title,
                    raw_lines: sub_lines,
                });
            }
        } else {
            final_sections.push(sec);
        }
    }

    final_sections
}

fn convert_section_to_cards(
    sec: &MdSection,
    repo_root: &Path,
    index: &RepoFileIndex,
    tier: DeckTier,
    used_ids: &mut HashSet<String>,
) -> Vec<Card> {
    let raw_text = sec.raw_lines.join("\n");
    let distilled_lines = compress_section_lines(&sec.raw_lines);
    if distilled_lines.is_empty() {
        return Vec::new();
    }

    // Chunk distilled lines into <= 175-token cards so no card violates the 200-token hard cap
    let mut chunks: Vec<Vec<String>> = Vec::new();
    let mut cur_chunk: Vec<String> = Vec::new();
    let mut cur_tokens = 0usize;
    const TARGET_CHUNK_CAP: usize = CARD_HARD_MAX_TOKENS - 25;

    for line in distilled_lines {
        let cost = estimate_tokens(&line) + 1;
        if !cur_chunk.is_empty() && cur_tokens + cost > TARGET_CHUNK_CAP {
            chunks.push(cur_chunk);
            cur_chunk = Vec::new();
            cur_tokens = 0;
        }
        // Truncate any single absurdly long line to stay under hard cap
        let safe_line = if cost > TARGET_CHUNK_CAP {
            format!("{}...", line.chars().take(420).collect::<String>())
        } else {
            line
        };
        cur_tokens += estimate_tokens(&safe_line) + 1;
        cur_chunk.push(safe_line);
    }
    if !cur_chunk.is_empty() {
        chunks.push(cur_chunk);
    }

    let base_slug = slugify_heading(&sec.title);
    let kind = infer_card_kind(&sec.title, &raw_text);
    let (paths, resolved_source_files, resolved_config_files) =
        extract_referenced_paths(&sec.title, &raw_text, index);
    let mentioned_symbols = extract_mentioned_symbols(&raw_text);
    let cmd_trigger = extract_cmd_trigger(&raw_text);
    let err_trigger = extract_err_trigger(&raw_text);
    let ask_keywords = extract_ask_keywords(&sec.title, &raw_text);

    // Build live `@` slices for top 2 resolved source files (pinning mentioned symbols if found!)
    let mut slices = Vec::new();
    let mut anchors = Vec::new();
    for src_rel in resolved_source_files.iter().take(2) {
        let full = repo_root.join(src_rel);
        let mut matched_syms = Vec::new();
        if let Ok(content) = fs::read_to_string(&full) {
            let file_syms = extract_symbols(&full, &content);
            for sym in &file_syms {
                let leaf = sym.name.rsplit('.').next().unwrap_or(&sym.name);
                if mentioned_symbols
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(leaf))
                    && !matched_syms
                        .iter()
                        .any(|s: &String| s.eq_ignore_ascii_case(leaf))
                {
                    matched_syms.push(leaf.to_string());
                }
            }
        }
        let include_callers = !matched_syms.is_empty();
        if let Some(first_sym) = matched_syms.first()
            && let Ok(a) = compute_anchor(repo_root, src_rel, Some(first_sym))
        {
            anchors.push(a);
        }
        slices.push(SliceSpec {
            path: src_rel.clone(),
            symbols: matched_syms.into_iter().take(4).collect(),
            include_callers,
        });
    }
    if anchors.is_empty() {
        for cfg_rel in resolved_config_files.iter().take(2) {
            if let Ok(a) = compute_anchor(repo_root, cfg_rel, None) {
                anchors.push(a);
            }
        }
    }

    let multi = chunks.len() > 1;
    let mut out = Vec::new();
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let raw_id = if multi {
            format!("{}-{}", base_slug, idx + 1)
        } else {
            base_slug.clone()
        };
        let id = ensure_unique_id(&raw_id, used_ids);
        let body = chunk.join("\n");

        let mut card = Card::new(id, kind, body);
        card.tier = tier;
        card.source = CardSource::Consolidate;
        card.priority = if matches!(kind, CardKind::Workflow | CardKind::Subsystem) {
            Priority::High
        } else {
            Priority::Normal
        };
        card.triggers = Triggers {
            paths: paths.clone(),
            cmd: cmd_trigger.clone(),
            err: err_trigger.clone(),
            ask: ask_keywords.clone(),
            always: false,
        };
        if idx == 0 {
            card.slices = slices.clone();
            card.anchors = anchors.clone();
        }
        out.push(card);
    }

    out
}

fn compress_section_lines(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut para_buf: Vec<String> = Vec::new();

    let flush_para = |buf: &mut Vec<String>, dest: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        let joined = buf.join(" ");
        let cleaned = clean_md_inline(&joined);
        buf.clear();
        if cleaned.is_empty() {
            return;
        }
        // Split long multi-sentence paragraphs cleanly into atomic `!` / `X` bullets
        for sent in split_sentences(&cleaned) {
            let s = sent.trim();
            if s.len() < 12 {
                continue;
            }
            let prefix = classify_line_prefix(s);
            dest.push(format!("{prefix} {s}"));
        }
    };

    for raw in lines {
        let trimmed = raw.trim();
        if trimmed.starts_with("```") {
            flush_para(&mut para_buf, &mut out);
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                // Convert executable command lines inside fenced code blocks into `>` workflow or `!` entries
                if let Some((cmd_part, comment)) = trimmed.split_once('#') {
                    let cmd_clean = cmd_part.trim();
                    let note = comment.trim();
                    if !cmd_clean.is_empty() {
                        let wf_name = infer_workflow_name(cmd_clean);
                        if let Some(name) = wf_name {
                            out.push(format!("> {name}: {cmd_clean}  # {note}"));
                        } else {
                            out.push(format!("! `{cmd_clean}` — {note}"));
                        }
                    }
                } else {
                    out.push(format!("! `{trimmed}`"));
                }
            }
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut para_buf, &mut out);
            continue;
        }

        // Skip Markdown table separator lines (`|---|---|`)
        if trimmed.starts_with('|') && trimmed.contains("---") {
            continue;
        }
        // Compress Markdown table rows into single compact `!` lines
        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            flush_para(&mut para_buf, &mut out);
            let cols: Vec<String> = trimmed
                .trim_matches('|')
                .split('|')
                .map(|c| clean_md_inline(c.trim()))
                .filter(|c| !c.is_empty() && c != "-")
                .collect();
            if cols.len() >= 2 && !is_table_header(&cols) {
                let compact = format!("{}: {}", cols[0], cols[1..].join(" | "));
                let prefix = classify_line_prefix(&compact);
                out.push(format!("{prefix} {compact}"));
            }
            continue;
        }

        // Bullet items: start a fresh atomic line
        if let Some(bullet) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            flush_para(&mut para_buf, &mut out);
            let cleaned = clean_md_inline(bullet);
            if !cleaned.is_empty() {
                para_buf.push(cleaned);
            }
            continue;
        }

        // Continuation line
        para_buf.push(trimmed.to_string());
    }
    flush_para(&mut para_buf, &mut out);
    out
}

fn is_table_header(cols: &[String]) -> bool {
    let first = cols[0].to_ascii_lowercase();
    matches!(
        first.as_str(),
        "path" | "changed" | "file" | "column" | "name" | "command"
    )
}

fn clean_md_inline(s: &str) -> String {
    s.replace("**", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_sentences(text: &str) -> Vec<String> {
    if text.len() <= 180 {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut in_ticks = false;
    for i in 0..chars.len() {
        let ch = chars[i];
        if ch == '`' {
            in_ticks = !in_ticks;
        }
        cur.push(ch);
        if !in_ticks
            && ch == '.'
            && chars.get(i + 1) == Some(&' ')
            && chars
                .get(i + 2)
                .is_some_and(|c| c.is_ascii_uppercase() || *c == '`')
            && cur.len() >= 40
        {
            out.push(cur.trim().to_string());
            cur.clear();
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn classify_line_prefix(line: &str) -> &'static str {
    let low = line.to_ascii_lowercase();
    if low.contains("never ")
        || low.contains("must not ")
        || low.contains("do not ")
        || low.contains("don't ")
        || low.contains("pitfall")
        || low.contains("fail to link")
        || low.contains("avoid ")
        || low.contains("ignored without")
        || low.contains("dropped")
    {
        "X"
    } else {
        "!"
    }
}

fn infer_workflow_name(cmd: &str) -> Option<String> {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }
    let first = parts[0].rsplit(['/', '\\']).next().unwrap_or(parts[0]);
    let stem = first
        .split('.')
        .next()
        .unwrap_or(first)
        .to_ascii_lowercase();
    if let Some(arg) = parts.get(1)
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && arg.len() <= 16
    {
        return Some(format!("{stem}-{}", arg.to_ascii_lowercase()));
    }
    None
}

fn infer_card_kind(title: &str, body: &str) -> CardKind {
    let low_t = title.to_ascii_lowercase();
    let low_b = body.to_ascii_lowercase();
    if low_t.contains("where")
        || low_t.contains("layout")
        || low_t.contains("overview")
        || low_t.contains("architecture")
    {
        CardKind::Arch
    } else if low_t.contains("log")
        || low_t.contains("crash")
        || low_t.contains("pitfall")
        || low_t.contains("gotcha")
    {
        CardKind::Gotcha
    } else if low_t.contains("build")
        || low_t.contains("publish")
        || low_t.contains("test")
        || low_t.contains("stop")
        || low_t.contains("deploy")
        || low_t.contains("migration")
    {
        CardKind::Workflow
    } else if low_b.contains(".cpp")
        || low_b.contains(".h")
        || low_b.contains(".rs")
        || low_b.contains(".ts")
        || low_b.contains(".py")
    {
        CardKind::Subsystem
    } else {
        CardKind::Workflow
    }
}

fn extract_referenced_paths(
    title: &str,
    body: &str,
    index: &RepoFileIndex,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    static TICK_RE: OnceLock<Regex> = OnceLock::new();
    let re = TICK_RE.get_or_init(|| Regex::new(r"`([^`\n]{3,120})`").unwrap());

    let mut path_globs: Vec<String> = Vec::new();
    let mut source_files: Vec<String> = Vec::new();
    let mut config_files: Vec<String> = Vec::new();

    let combined = format!("{title}\n{body}");
    let mut raw_tokens: Vec<String> = re
        .captures_iter(&combined)
        .filter_map(|c| c.get(1).map(|m| m.as_str().trim().to_string()))
        .collect();

    // Also inspect parenthesized paths in title (e.g. `(DboClient\Tool\TimelessLauncher)`)
    for word in title.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',')) {
        if word.contains('\\') || word.contains('/') || word.contains('.') {
            raw_tokens.push(word.to_string());
        }
    }

    for token in raw_tokens {
        // Grab leading path-like token if snippet has args (e.g. `scripts\build.ps1 client`)
        let candidate = token.split_whitespace().next().unwrap_or(&token);
        let norm = normalize_rel_path(candidate.trim_end_matches(['/', '\\', ',', '.', ':']));
        if norm.len() < 3 || norm.starts_with('/') || norm.starts_with("http") || norm.contains('<')
        {
            continue;
        }
        let low = norm.to_ascii_lowercase();

        // 1. Exact directory match in repo -> glob `dir/**`
        if let Some(exact_dir) = index.dirs.get(&low) {
            let glob = format!("{exact_dir}/**");
            if !path_globs.contains(&glob) {
                path_globs.push(glob);
            }
            continue;
        }

        // 2. Exact file path match in repo
        let resolved = if let Some(exact) = index.exact_paths.get(&low) {
            Some(exact.clone())
        } else if !low.contains('/')
            && let Some(matches) = index.by_basename.get(&low)
            && matches.len() == 1
        {
            Some(matches[0].clone())
        } else if low.contains('/') {
            // Suffix match (e.g. `AccountWeb/src/rules.ts` -> `DboServer/AccountWeb/src/rules.ts`)
            let suffix = format!("/{low}");
            index
                .exact_paths
                .iter()
                .find(|(k, _)| k.ends_with(&suffix))
                .map(|(_, v)| v.clone())
        } else {
            None
        };

        if let Some(rel) = resolved {
            if !path_globs.contains(&rel) {
                path_globs.push(rel.clone());
            }
            let p = Path::new(&rel);
            if is_searchable_source(p) {
                if !source_files.contains(&rel) {
                    source_files.push(rel);
                }
            } else if !config_files.contains(&rel) {
                config_files.push(rel);
            }
        } else if (norm.contains('/') || norm.contains('*'))
            && !norm.starts_with('-')
            && norm
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '*'))
        {
            // Keep explicit repo-like path globs (e.g., `migrations/**` or `styles/tokens.css`)
            let glob = if token.ends_with('/') || token.ends_with('\\') {
                format!("{norm}/**")
            } else {
                norm
            };
            if !path_globs.contains(&glob) {
                path_globs.push(glob);
            }
        }
    }

    // Limit triggers to keep card headers crisp
    path_globs.truncate(8);
    (path_globs, source_files, config_files)
}

fn extract_mentioned_symbols(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in body.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '`' | '(' | ')' | ',' | ';' | ':' | '[' | ']' | '"' | '\'' | '<' | '>' | '*' | '='
            )
    }) {
        let tok = raw.trim_matches(|c: char| c == '.' || c == '-' || c == '_');
        if tok.len() < 4
            || tok.contains('/')
            || tok.contains('\\')
            || tok.contains('.')
            || !tok
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            continue;
        }
        let has_internal_upper = tok.chars().skip(1).any(|c| c.is_ascii_uppercase());
        let has_underscore = tok.contains('_');
        if (has_internal_upper || has_underscore) && seen.insert(tok.to_string()) {
            out.push(tok.to_string());
        }
    }
    out
}

fn extract_cmd_trigger(body: &str) -> Option<String> {
    let low = body.to_ascii_lowercase();
    let mut cmds: Vec<&str> = Vec::new();
    for (needle, pat) in [
        ("build.ps1", r"build\.ps1"),
        ("servers.ps1", r"servers\.ps1"),
        ("client.ps1", r"client\.ps1"),
        ("msbuild", r"msbuild"),
        ("deploy-servers.py", r"deploy-servers\.py"),
        ("publish-client.py", r"publish-client\.py"),
        ("timeless-admin", r"timeless-admin"),
        ("timeless_admin.py", r"timeless_admin\.py"),
        ("testclient", r"TestClient"),
        ("remote.py", r"remote\.py"),
        ("pnpm ", r"pnpm"),
        ("cargo ", r"cargo"),
        ("pytest", r"pytest"),
        ("sqlx ", r"sqlx"),
    ] {
        if low.contains(needle) {
            cmds.push(pat);
        }
    }
    if cmds.is_empty() {
        None
    } else {
        cmds.truncate(5);
        Some(format!("({})", cmds.join("|")))
    }
}

fn extract_err_trigger(body: &str) -> Option<String> {
    static ERR_RE: OnceLock<Regex> = OnceLock::new();
    let re = ERR_RE.get_or_init(|| {
        Regex::new(r"\b(ERR_[A-Z0-9_]+|GQ_[A-Z0-9_]+|[A-Z][a-zA-Z]+Error)\b").unwrap()
    });
    let mut errs = Vec::new();
    for cap in re.captures_iter(body) {
        if let Some(m) = cap.get(1) {
            let s = m.as_str().to_string();
            if !errs.contains(&s) {
                errs.push(s);
                if errs.len() >= 4 {
                    break;
                }
            }
        }
    }
    if errs.is_empty() {
        None
    } else {
        Some(errs.join("|"))
    }
}

fn extract_ask_keywords(title: &str, body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for tok in split_ident_tokens(title) {
        if tok.len() >= 2 && !is_import_stopword(&tok) && seen.insert(tok.clone()) {
            out.push(tok);
        }
    }

    // Add top distinctive CamelCase/technical terms from body
    for sym in extract_mentioned_symbols(body).into_iter().take(12) {
        let low = sym.to_ascii_lowercase();
        if low.len() >= 4 && !is_import_stopword(&low) && seen.insert(low.clone()) {
            out.push(low);
            if out.len() >= 10 {
                break;
            }
        }
    }

    // Fill from frequent technical tokens if needed
    if out.len() < 6 {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for tok in split_ident_tokens(body) {
            if tok.len() >= 4 && !is_import_stopword(&tok) {
                *counts.entry(tok).or_insert(0) += 1;
            }
        }
        let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (tok, _) in ranked {
            if seen.insert(tok.clone()) {
                out.push(tok);
                if out.len() >= 10 {
                    break;
                }
            }
        }
    }

    out.truncate(10);
    out
}

fn slugify_heading(title: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    let bounded: String = trimmed.chars().take(36).collect();
    let final_slug = bounded.trim_end_matches('-').to_string();
    if final_slug.is_empty() {
        "imported-card".to_string()
    } else {
        final_slug
    }
}

fn ensure_unique_id(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    for n in 2..99 {
        let cand = format!("{base}-{n}");
        if used.insert(cand.clone()) {
            return cand;
        }
    }
    format!("{base}-x")
}

fn is_import_stopword(w: &str) -> bool {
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
            | "they"
            | "them"
            | "their"
            | "there"
            | "here"
            | "only"
            | "every"
            | "once"
            | "never"
            | "always"
            | "must"
            | "should"
            | "before"
            | "after"
            | "below"
            | "above"
            | "files"
            | "file"
            | "folder"
            | "things"
            | "working"
            | "notes"
            | "other"
            | "same"
            | "each"
            | "both"
            | "also"
            | "then"
            | "than"
            | "without"
            | "through"
            | "under"
            | "uses"
            | "used"
            | "using"
            | "runs"
            | "running"
            | "kept"
            | "keep"
            | "keeps"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn imports_fixture_agents_md_into_budgeted_triggered_cards() {
        let fx = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("evals")
            .join("fixtures")
            .join("acme_app");
        let report = import_markdown_doc(&fx, &fx.join("AGENTS.md"), DeckTier::Repo).unwrap();
        assert!(
            report.cards.len() >= 6,
            "expected >=6 cards, got {}",
            report.cards.len()
        );
        assert!(
            report.slices_attached >= 2,
            "expected auto-attached live slices, got {}",
            report.slices_attached
        );
        for card in &report.cards {
            let t = estimate_tokens(&card.body);
            assert!(
                t <= CARD_HARD_MAX_TOKENS,
                "imported card '{}' exceeded 200t cap: {t}t",
                card.id
            );
            assert!(
                !card.triggers.is_empty(),
                "imported card '{}' should have triggers",
                card.id
            );
        }
    }
}
