use ignore::WalkBuilder;
use std::fs;
use std::path::Path;

use crate::deck::normalize_rel_path;

#[derive(Debug, Clone, Default)]
pub struct CallerSites {
    pub source: Vec<String>,
    pub tests: Vec<String>,
}

impl CallerSites {
    pub fn is_empty(&self) -> bool {
        self.source.is_empty() && self.tests.is_empty()
    }

    pub fn format_compact(&self) -> String {
        let mut all = self.source.clone();
        all.extend(self.tests.iter().cloned());
        all.join(", ")
    }
}

pub struct CallerTarget<'a> {
    pub symbol: &'a str,
    pub exclude_def: Option<(&'a str, usize, usize)>,
}

pub fn is_ignored_dir_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    matches!(
        low.as_str(),
        ".git"
            | "target"
            | "node_modules"
            | "dist"
            | "build"
            | ".venv"
            | "__pycache__"
            | "thirdparty"
            | "third_party"
            | "vendor"
            | "external"
            | "backups"
            | "logs"
            | "executionenv"
            | "pack"
            | ".pytest_cache"
            | ".ruff_cache"
    )
}

/// Single-pass `.gitignore`-aware word-boundary search resolving callers for multiple symbols.
/// Scans the defining file's nearest subproject directory first for fast results on huge monorepos,
/// then widens to the repo root only if targets still have zero callers.
pub fn find_callers_batch(
    repo_root: &Path,
    targets: &[CallerTarget<'_>],
    max_sites: usize,
) -> Vec<CallerSites> {
    let mut results = vec![CallerSites::default(); targets.len()];
    if targets.is_empty() {
        return results;
    }

    let excl_norms: Vec<Option<(String, usize, usize)>> = targets
        .iter()
        .map(|t| t.exclude_def.map(|(p, s, e)| (normalize_rel_path(p), s, e)))
        .collect();

    let local_scope = excl_norms
        .first()
        .and_then(|opt| opt.as_ref())
        .and_then(|(rel, _, _)| {
            let parts: Vec<&str> = rel.split('/').collect();
            if parts.len() >= 3 {
                let candidate = repo_root.join(parts[0]).join(parts[1]);
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
            None
        });

    let mut visited = std::collections::HashSet::new();
    if let Some(scope_dir) = &local_scope {
        scan_dir_for_callers(
            repo_root,
            scope_dir,
            targets,
            &excl_norms,
            max_sites,
            1500,
            &mut visited,
            &mut results,
        );
    }

    let need_wider = results
        .iter()
        .any(|r| r.source.is_empty() && r.tests.is_empty());
    if need_wider {
        scan_dir_for_callers(
            repo_root,
            repo_root,
            targets,
            &excl_norms,
            max_sites,
            3000,
            &mut visited,
            &mut results,
        );
    }

    for sites in &mut results {
        let rem_for_tests = max_sites.saturating_sub(sites.source.len());
        sites
            .tests
            .truncate(rem_for_tests.max(if sites.source.is_empty() {
                max_sites
            } else {
                0
            }));
    }
    results
}

#[allow(clippy::too_many_arguments)]
fn scan_dir_for_callers(
    repo_root: &Path,
    scan_root: &Path,
    targets: &[CallerTarget<'_>],
    excl_norms: &[Option<(String, usize, usize)>],
    max_sites: usize,
    max_files: usize,
    visited: &mut std::collections::HashSet<String>,
    results: &mut [CallerSites],
) {
    let walker = WalkBuilder::new(scan_root)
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

    let mut files_scanned = 0usize;
    for entry in walker.flatten() {
        if files_scanned >= max_files {
            break;
        }
        let path = entry.path();
        if !path.is_file() || !is_searchable_source(path) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() > 512 * 1024 {
            continue;
        }

        let rel = path
            .strip_prefix(repo_root)
            .ok()
            .and_then(|p| p.to_str())
            .map(normalize_rel_path)
            .unwrap_or_default();
        if rel.is_empty() || !visited.insert(rel.clone()) {
            continue;
        }
        files_scanned += 1;

        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };

        let matching_idxs: Vec<usize> = targets
            .iter()
            .enumerate()
            .filter(|(i, t)| {
                t.symbol.len() >= 2
                    && (results[*i].source.len() < max_sites || results[*i].tests.len() < 2)
                    && content.contains(t.symbol)
            })
            .map(|(i, _)| i)
            .collect();

        if matching_idxs.is_empty() {
            continue;
        }

        let is_test = is_test_path(&rel);

        for ti in matching_idxs {
            let symbol = targets[ti].symbol;
            let excl = &excl_norms[ti];
            for (idx, line) in content.lines().enumerate() {
                let line_no = idx + 1;
                if let Some((ep, s, e)) = excl
                    && *ep == rel
                    && line_no >= *s
                    && line_no <= *e
                {
                    continue;
                }
                let trimmed = line.trim();
                if trimmed.starts_with("//")
                    || trimmed.starts_with('#')
                    || trimmed.starts_with("/*")
                    || trimmed.starts_with("use ")
                    || trimmed.starts_with("pub use ")
                    || trimmed.starts_with("import ")
                    || trimmed.starts_with("from ")
                {
                    continue;
                }
                if contains_word(trimmed, symbol) {
                    let label = format!("{rel}:{line_no}");
                    if is_test {
                        if results[ti].tests.len() < 2 {
                            results[ti].tests.push(label);
                        }
                    } else if results[ti].source.len() < max_sites {
                        results[ti].source.push(label);
                    }
                    break;
                }
            }
        }

        if results
            .iter()
            .all(|r| r.source.len() >= max_sites && r.tests.len() >= 2)
        {
            break;
        }
    }
}

/// Fast `.gitignore`-aware word-boundary search for live references/callers of a single `symbol`.
pub fn find_callers(
    repo_root: &Path,
    symbol: &str,
    exclude_def: Option<(&str, usize, usize)>,
    max_sites: usize,
) -> CallerSites {
    find_callers_batch(
        repo_root,
        &[CallerTarget {
            symbol,
            exclude_def,
        }],
        max_sites,
    )
    .into_iter()
    .next()
    .unwrap_or_default()
}

pub fn contains_word(haystack: &str, needle: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let left_ok = abs == 0 || !is_ident_byte(hb[abs - 1]);
        let right_idx = abs + nb.len();
        let right_ok = right_idx == hb.len() || !is_ident_byte(hb[right_idx]);
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub fn is_searchable_source(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "py"
            | "go"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "hpp"
            | "cs"
            | "java"
            | "kt"
    )
}

pub fn is_test_path(rel: &str) -> bool {
    let low = rel.to_ascii_lowercase();
    low.starts_with("tests/")
        || low.contains("/tests/")
        || low.contains("__tests__")
        || low.ends_with("_test.rs")
        || low.ends_with("_test.go")
        || low.ends_with(".test.ts")
        || low.ends_with(".spec.ts")
        || low.ends_with(".test.js")
        || low.ends_with(".spec.js")
        || low.contains("test_")
}
