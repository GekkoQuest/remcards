use ignore::WalkBuilder;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::anchor::compute_anchor;
use crate::deck::{
    Card, CardKind, CardSource, Deck, DeckTier, Priority, SliceSpec, Triggers, estimate_tokens,
    normalize_rel_path,
};
use crate::hydrate::callers::is_ignored_dir_name;

#[derive(Debug, Clone)]
pub struct ScanReport {
    pub generated: Vec<Card>,
    pub ecosystems: Vec<String>,
    pub existing_docs_audit: Vec<(String, usize)>,
}

/// Deterministic zero-LLM repository analyzer (<50ms).
/// Generates anchored, live-sliced starter cards for immediate Turn-1 efficiency on cold-start repos.
pub fn scan_repo(repo_root: &Path, tier: DeckTier) -> ScanReport {
    let mut generated = Vec::new();
    let mut ecosystems = Vec::new();
    let mut existing_docs_audit = Vec::new();

    for doc in ["CLAUDE.md", "AGENTS.md", "GEMINI.md"] {
        if let Ok(raw) = fs::read_to_string(repo_root.join(doc)) {
            let tok = estimate_tokens(&raw);
            if tok >= 400 {
                existing_docs_audit.push((doc.to_string(), tok));
            }
        }
    }

    if let Some(card) = scan_rust_project(repo_root, tier) {
        ecosystems.push("rust".to_string());
        generated.push(card);
    }
    if let Some(card) = scan_node_project(repo_root, tier) {
        ecosystems.push("node".to_string());
        generated.push(card);
    }
    if let Some(card) = scan_msbuild_project(repo_root, tier) {
        ecosystems.push("msbuild".to_string());
        generated.push(card);
    }
    if let Some(card) = scan_python_project(repo_root, tier) {
        ecosystems.push("python".to_string());
        generated.push(card);
    }
    if let Some(card) = scan_go_project(repo_root, tier) {
        ecosystems.push("go".to_string());
        generated.push(card);
    }
    if let Some(card) = scan_scripts_dir(repo_root, tier) {
        ecosystems.push("scripts".to_string());
        generated.push(card);
    }
    if let Some(card) = scan_task_runner(repo_root, tier) {
        ecosystems.push("task-runner".to_string());
        generated.push(card);
    }
    if let Some(card) = scan_ci_workflows(repo_root, tier) {
        ecosystems.push("github-actions".to_string());
        generated.push(card);
    }
    if let Some(card) = scan_repo_layout(repo_root, tier) {
        generated.push(card);
    }

    ScanReport {
        generated,
        ecosystems,
        existing_docs_audit,
    }
}

/// Merges newly scanned cards into `deck` without overwriting existing card IDs.
pub fn merge_scanned_into_deck(deck: &mut Deck, scanned: Vec<Card>) -> Vec<String> {
    let mut added = Vec::new();
    for card in scanned {
        if !deck.cards.contains_key(&card.id) {
            added.push(card.id.clone());
            deck.insert(card);
        }
    }
    added
}

fn scan_rust_project(repo_root: &Path, tier: DeckTier) -> Option<Card> {
    let cargo_path = repo_root.join("Cargo.toml");
    let raw = fs::read_to_string(&cargo_path).ok()?;

    let mut pkg_name = None;
    let mut is_workspace = false;
    let mut in_package = false;
    for line in raw.lines() {
        let t = line.trim();
        if t == "[workspace]" {
            is_workspace = true;
            in_package = false;
        } else if t == "[package]" {
            in_package = true;
        } else if t.starts_with('[') {
            in_package = false;
        } else if in_package
            && t.starts_with("name")
            && let Some((_, rhs)) = t.split_once('=')
        {
            pkg_name = Some(rhs.trim().trim_matches('"').to_string());
        }
    }

    let mut body = Vec::new();
    if let Some(name) = pkg_name {
        body.push(format!(
            "! Rust {} `{name}`; prefer `rem_run` for distilled test/clippy output.",
            if is_workspace { "workspace" } else { "crate" }
        ));
    } else if is_workspace {
        body.push(
            "! Rust workspace repo; run crate-scoped `cargo test -p <crate>` when iterating."
                .to_string(),
        );
    }
    body.push("> test: cargo test".to_string());
    body.push("> check: cargo check --all-targets".to_string());
    body.push("> clippy: cargo clippy --all-targets -- -D warnings".to_string());
    body.push("> build: cargo build --release".to_string());

    let mut card = Card::new("rust-workflow", CardKind::Workflow, body.join("\n"));
    card.tier = tier;
    card.source = CardSource::Scan;
    card.priority = Priority::High;
    card.triggers = Triggers {
        paths: vec!["Cargo.toml".into(), "src/**/*.rs".into()],
        cmd: Some(r"^cargo\b".into()),
        err: Some(r"error\[E\d+\]|test result: FAILED".into()),
        ask: vec![
            "rust".into(),
            "cargo".into(),
            "test".into(),
            "build".into(),
            "clippy".into(),
            "compile".into(),
        ],
        always: false,
    };
    if let Ok(anchor) = compute_anchor(repo_root, "Cargo.toml", None) {
        card.anchors.push(anchor);
    }
    for entry in ["src/lib.rs", "src/main.rs"] {
        if repo_root.join(entry).exists() {
            card.slices.push(SliceSpec {
                path: entry.to_string(),
                symbols: Vec::new(),
                include_callers: false,
            });
            break;
        }
    }
    Some(card)
}

fn scan_node_project(repo_root: &Path, tier: DeckTier) -> Option<Card> {
    let pkg_path = repo_root.join("package.json");
    let raw = fs::read_to_string(&pkg_path).ok()?;
    let json: Value = serde_json::from_str(&raw).ok()?;

    let (pm, lockfile) = if repo_root.join("pnpm-lock.yaml").exists() {
        ("pnpm", Some("pnpm-lock.yaml"))
    } else if repo_root.join("bun.lock").exists() || repo_root.join("bun.lockb").exists() {
        ("bun", Some("bun.lock"))
    } else if repo_root.join("yarn.lock").exists() {
        ("yarn", Some("yarn.lock"))
    } else {
        ("npm", None)
    };

    let mut body = Vec::new();
    if let Some(lf) = lockfile {
        body.push(format!("! Package manager: `{pm}` (pinned by `{lf}`)."));
        if pm != "npm" {
            body.push(format!("X Do NOT run `npm` or `npx` here; use `{pm}`."));
        }
    }

    let run_prefix = if pm == "npm" { "npm run" } else { pm };
    if let Some(scripts) = json.get("scripts").and_then(|v| v.as_object()) {
        for key in ["test", "build", "typecheck", "lint", "check", "dev"] {
            if let Some(val) = scripts.get(key).and_then(|v| v.as_str()) {
                let cmd = if key == "test" && pm == "npm" {
                    "npm test".to_string()
                } else {
                    format!("{run_prefix} {key}")
                };
                body.push(format!("> {key}: {cmd}  # {val}"));
            }
        }
    }

    if body.is_empty() {
        body.push(format!("> test: {pm} test"));
    }

    let mut card = Card::new("node-workflow", CardKind::Workflow, body.join("\n"));
    card.tier = tier;
    card.source = CardSource::Scan;
    card.priority = Priority::High;
    card.triggers = Triggers {
        paths: vec!["package.json".into(), "src/**/*.{ts,tsx,js,jsx}".into()],
        cmd: Some(r"^(npm|pnpm|yarn|bun|npx|vitest|jest|tsc)\b".into()),
        err: Some(r"error TS\d+|ERR_PNPM|ENOENT".into()),
        ask: vec![
            "node".into(),
            "npm".into(),
            "pnpm".into(),
            "test".into(),
            "build".into(),
            "lint".into(),
            "typecheck".into(),
            "scripts".into(),
        ],
        always: false,
    };
    if let Ok(anchor) = compute_anchor(repo_root, "package.json", Some("scripts"))
        .or_else(|_| compute_anchor(repo_root, "package.json", None))
    {
        card.anchors.push(anchor);
    }
    Some(card)
}

fn scan_python_project(repo_root: &Path, tier: DeckTier) -> Option<Card> {
    let pyproj = repo_root.join("pyproject.toml");
    let raw = fs::read_to_string(&pyproj).ok()?;

    let runner = if repo_root.join("uv.lock").exists() || raw.contains("[tool.uv") {
        "uv run"
    } else if repo_root.join("poetry.lock").exists() || raw.contains("[tool.poetry") {
        "poetry run"
    } else {
        ""
    };
    let prefix = |cmd: &str| {
        if runner.is_empty() {
            cmd.to_string()
        } else {
            format!("{runner} {cmd}")
        }
    };

    let mut body = Vec::new();
    if !runner.is_empty() {
        body.push(format!("! Python env managed via `{runner}`."));
    }
    body.push(format!("> test: {}", prefix("pytest")));
    if raw.contains("ruff") {
        body.push(format!("> lint: {}", prefix("ruff check .")));
    }
    if raw.contains("mypy") {
        body.push(format!("> typecheck: {}", prefix("mypy .")));
    }

    let mut card = Card::new("python-workflow", CardKind::Workflow, body.join("\n"));
    card.tier = tier;
    card.source = CardSource::Scan;
    card.triggers = Triggers {
        paths: vec!["pyproject.toml".into(), "**/*.py".into()],
        cmd: Some(r"^(pytest|python|uv|poetry|ruff|mypy)\b".into()),
        err: Some(r"ModuleNotFoundError|FAILED .*\.py::".into()),
        ask: vec![
            "python".into(),
            "pytest".into(),
            "ruff".into(),
            "test".into(),
            "lint".into(),
        ],
        always: false,
    };
    if let Ok(anchor) = compute_anchor(repo_root, "pyproject.toml", None) {
        card.anchors.push(anchor);
    }
    Some(card)
}

fn scan_go_project(repo_root: &Path, tier: DeckTier) -> Option<Card> {
    let gomod = repo_root.join("go.mod");
    if !gomod.exists() {
        return None;
    }
    let body = "> test: go test ./...\n> vet: go vet ./...\n> build: go build ./...";
    let mut card = Card::new("go-workflow", CardKind::Workflow, body);
    card.tier = tier;
    card.source = CardSource::Scan;
    card.triggers = Triggers {
        paths: vec!["go.mod".into(), "**/*.go".into()],
        cmd: Some(r"^go\b".into()),
        err: Some(r"--- FAIL:|cannot find package".into()),
        ask: vec!["go".into(), "golang".into(), "test".into(), "build".into()],
        always: false,
    };
    if let Ok(anchor) = compute_anchor(repo_root, "go.mod", None) {
        card.anchors.push(anchor);
    }
    Some(card)
}

fn scan_task_runner(repo_root: &Path, tier: DeckTier) -> Option<Card> {
    let (file_name, tool) = if repo_root.join("Justfile").exists() {
        ("Justfile", "just")
    } else if repo_root.join("justfile").exists() {
        ("justfile", "just")
    } else if repo_root.join("Makefile").exists() {
        ("Makefile", "make")
    } else {
        return None;
    };

    let raw = fs::read_to_string(repo_root.join(file_name)).ok()?;
    let mut targets = Vec::new();
    for line in raw.lines() {
        if line.starts_with(' ')
            || line.starts_with('\t')
            || line.starts_with('#')
            || line.starts_with('.')
        {
            continue;
        }
        if let Some((lhs, _)) = line.split_once(':') {
            let t = lhs.split_whitespace().next().unwrap_or("");
            if !t.is_empty()
                && !t.contains('=')
                && !t.contains('$')
                && t.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && !targets.contains(&t.to_string())
            {
                targets.push(t.to_string());
                if targets.len() >= 8 {
                    break;
                }
            }
        }
    }
    if targets.is_empty() {
        return None;
    }

    let body = format!(
        "! `{file_name}` targets: {}\n> tasks: {tool} {}",
        targets.join(", "),
        targets[0]
    );
    let mut card = Card::new("task-runner", CardKind::Command, body);
    card.tier = tier;
    card.source = CardSource::Scan;
    card.triggers = Triggers {
        paths: vec![file_name.to_string()],
        cmd: Some(format!(r"^{tool}\b")),
        err: None,
        ask: vec![
            tool.to_string(),
            "targets".into(),
            "tasks".into(),
            "build".into(),
        ],
        always: false,
    };
    if let Ok(anchor) = compute_anchor(repo_root, file_name, None) {
        card.anchors.push(anchor);
    }
    Some(card)
}

fn scan_ci_workflows(repo_root: &Path, tier: DeckTier) -> Option<Card> {
    let wf_dir = repo_root.join(".github").join("workflows");
    let entries = fs::read_dir(&wf_dir).ok()?;
    let mut cmds = Vec::new();
    let mut anchors = Vec::new();

    for entry in entries.flatten().take(4) {
        let p = entry.path();
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext != "yml" && ext != "yaml" {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&p) {
            for line in raw.lines() {
                let t = line.trim();
                if let Some(after) = t.strip_prefix("run:") {
                    let c = after.trim().trim_matches('"').trim_matches('\'');
                    if !c.is_empty() && c != "|" && c != ">" && !cmds.contains(&c.to_string()) {
                        cmds.push(c.to_string());
                        if cmds.len() >= 5 {
                            break;
                        }
                    }
                }
            }
            if let Ok(rel) = p.strip_prefix(repo_root)
                && let Some(rel_s) = rel.to_str()
                && let Ok(a) = compute_anchor(repo_root, &normalize_rel_path(rel_s), None)
            {
                anchors.push(a);
            }
        }
    }
    if cmds.is_empty() {
        return None;
    }

    let body = format!(
        "! CI checks in `.github/workflows/`: {}",
        cmds.iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join("; ")
    );
    let mut card = Card::new("ci-checks", CardKind::Workflow, body);
    card.tier = tier;
    card.source = CardSource::Scan;
    card.anchors = anchors;
    card.triggers = Triggers {
        paths: vec![".github/workflows/**".into()],
        cmd: None,
        err: None,
        ask: vec![
            "ci".into(),
            "github".into(),
            "workflow".into(),
            "checks".into(),
            "pipeline".into(),
        ],
        always: false,
    };
    Some(card)
}

fn scan_msbuild_project(repo_root: &Path, tier: DeckTier) -> Option<Card> {
    let mut slns = Vec::new();
    let mut props = Vec::new();

    for p in [
        "Directory.Build.props",
        "OutputPaths.props",
        "Directory.Build.targets",
    ] {
        if repo_root.join(p).exists() {
            props.push(p.to_string());
        }
    }

    let walker = WalkBuilder::new(repo_root)
        .hidden(true)
        .git_ignore(true)
        .require_git(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .max_depth(Some(2))
        .filter_entry(|e| {
            !e.file_type().is_some_and(|ft| ft.is_dir())
                || !e.file_name().to_str().is_some_and(is_ignored_dir_name)
        })
        .build();

    for entry in walker.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("sln"))
            && let Ok(rel) = p.strip_prefix(repo_root)
            && let Some(s) = rel.to_str()
        {
            slns.push(normalize_rel_path(s));
        }
    }
    slns.sort();

    if slns.is_empty() && props.is_empty() {
        return None;
    }

    let mut body = Vec::new();
    if !slns.is_empty() {
        body.push(format!("! MSBuild solutions: {}", slns.join(", ")));
    }
    if !props.is_empty() {
        body.push(format!("! Shared MSBuild props: {}", props.join(", ")));
    }
    if let Some(first) = slns.first() {
        body.push(format!(
            "> build-sln: MSBuild {first} -p:Configuration=Release -p:Platform=x64"
        ));
    }

    let mut card = Card::new("msbuild-workflow", CardKind::Workflow, body.join("\n"));
    card.tier = tier;
    card.source = CardSource::Scan;
    card.priority = Priority::High;
    card.triggers = Triggers {
        paths: vec!["**/*.sln".into(), "**/*.vcxproj".into(), "*.props".into()],
        cmd: Some(r"^(msbuild|MSBuild|devenv)\b".into()),
        err: Some(r"error (C|LNK|MSB)\d+".into()),
        ask: vec![
            "msbuild".into(),
            "sln".into(),
            "solution".into(),
            "vcxproj".into(),
            "build".into(),
            "props".into(),
            "compile".into(),
            "link".into(),
        ],
        always: false,
    };
    for p in props.iter().take(2) {
        if let Ok(a) = compute_anchor(repo_root, p, None) {
            card.anchors.push(a);
        }
    }
    Some(card)
}

fn scan_scripts_dir(repo_root: &Path, tier: DeckTier) -> Option<Card> {
    let dir = repo_root.join("scripts");
    let entries = fs::read_dir(&dir).ok()?;
    let mut ps1 = Vec::new();
    let mut sh = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.ends_with(".ps1") {
            ps1.push(format!("scripts/{name}"));
        } else if name.ends_with(".sh") || name.ends_with(".py") {
            sh.push(format!("scripts/{name}"));
        }
    }
    ps1.sort();
    sh.sort();
    if ps1.is_empty() && sh.is_empty() {
        return None;
    }

    let mut body = Vec::new();
    if !ps1.is_empty() {
        body.push(format!(
            "! PowerShell scripts: {}",
            ps1.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    if !sh.is_empty() {
        body.push(format!(
            "! Helper scripts: {}",
            sh.iter().take(8).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let mut card = Card::new("repo-scripts", CardKind::Command, body.join("\n"));
    card.tier = tier;
    card.source = CardSource::Scan;
    card.triggers = Triggers {
        paths: vec!["scripts/**".into()],
        cmd: Some(r"(scripts[/\\]|\.ps1\b)".into()),
        err: None,
        ask: vec![
            "scripts".into(),
            "script".into(),
            "build".into(),
            "start".into(),
            "stop".into(),
            "deploy".into(),
        ],
        always: false,
    };
    Some(card)
}

fn scan_repo_layout(repo_root: &Path, tier: DeckTier) -> Option<Card> {
    // Fair per-top-level-directory scan so one huge directory never starves sibling folders
    let mut dir_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut ext_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut entrypoints: Vec<String> = Vec::new();
    let mut total_files = 0usize;

    let top_entries = fs::read_dir(repo_root).ok()?;
    let mut top_dirs = Vec::new();

    for entry in top_entries.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || is_ignored_dir_name(name) {
            continue;
        }
        if p.is_dir() {
            top_dirs.push((name.to_string(), p));
        } else if p.is_file() {
            total_files += 1;
            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                let ext_low = ext.to_ascii_lowercase();
                if matches!(
                    ext_low.as_str(),
                    "rs" | "ts"
                        | "tsx"
                        | "js"
                        | "jsx"
                        | "py"
                        | "go"
                        | "c"
                        | "cpp"
                        | "h"
                        | "hpp"
                        | "java"
                        | "cs"
                        | "ps1"
                ) {
                    *ext_counts.entry(ext_low).or_insert(0) += 1;
                }
            }
        }
    }

    for (dir_name, dir_path) in top_dirs {
        let walker = WalkBuilder::new(&dir_path)
            .hidden(true)
            .git_ignore(true)
            .require_git(false)
            .git_global(false)
            .git_exclude(false)
            .parents(false)
            .max_depth(Some(5))
            .filter_entry(|e| {
                !e.file_type().is_some_and(|ft| ft.is_dir())
                    || !e.file_name().to_str().is_some_and(is_ignored_dir_name)
            })
            .build();

        let mut count_in_dir = 0usize;
        for entry in walker.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            count_in_dir += 1;
            total_files += 1;
            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                let ext_low = ext.to_ascii_lowercase();
                if matches!(
                    ext_low.as_str(),
                    "rs" | "ts"
                        | "tsx"
                        | "js"
                        | "jsx"
                        | "py"
                        | "go"
                        | "c"
                        | "cpp"
                        | "h"
                        | "hpp"
                        | "java"
                        | "cs"
                        | "ps1"
                ) {
                    *ext_counts.entry(ext_low).or_insert(0) += 1;
                }
            }
            if let Ok(rel) = p.strip_prefix(repo_root)
                && let Some(rel_s) = rel.to_str()
            {
                let norm = normalize_rel_path(rel_s);
                if matches!(
                    norm.as_str(),
                    "src/main.rs"
                        | "src/lib.rs"
                        | "src/index.ts"
                        | "src/app.ts"
                        | "main.go"
                        | "app.py"
                ) {
                    entrypoints.push(norm);
                }
            }
            if count_in_dir >= 600 {
                break;
            }
        }
        if count_in_dir > 0 {
            dir_counts.insert(format!("{dir_name}/"), count_in_dir);
        }
    }

    if total_files == 0 {
        return None;
    }

    let mut dirs_sorted: Vec<(String, usize)> = dir_counts.into_iter().collect();
    dirs_sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top_dirs_fmt: Vec<String> = dirs_sorted
        .into_iter()
        .take(8)
        .map(|(d, c)| {
            if c >= 600 {
                format!("{d}(600+)")
            } else {
                format!("{d}({c})")
            }
        })
        .collect();

    let mut exts_sorted: Vec<(String, usize)> = ext_counts.into_iter().collect();
    exts_sorted.sort_by_key(|a| std::cmp::Reverse(a.1));
    let top_langs: Vec<String> = exts_sorted
        .into_iter()
        .take(5)
        .map(|(e, c)| format!(".{e}:{c}"))
        .collect();

    let mut lines = Vec::new();
    if !top_dirs_fmt.is_empty() {
        lines.push(format!("! Layout: {}", top_dirs_fmt.join(", ")));
    }
    if !top_langs.is_empty() {
        lines.push(format!("! Languages: {}", top_langs.join(", ")));
    }
    if !entrypoints.is_empty() {
        lines.push(format!("! Entrypoints: {}", entrypoints.join(", ")));
    }
    if lines.is_empty() {
        return None;
    }

    let mut card = Card::new("repo-layout", CardKind::Arch, lines.join("\n"));
    card.tier = tier;
    card.source = CardSource::Scan;
    card.triggers = Triggers {
        paths: Vec::new(),
        cmd: None,
        err: None,
        ask: vec![
            "architecture".into(),
            "structure".into(),
            "layout".into(),
            "overview".into(),
            "entrypoint".into(),
            "repo".into(),
        ],
        always: false,
    };
    for ep in entrypoints.into_iter().take(2) {
        card.slices.push(SliceSpec {
            path: ep,
            symbols: Vec::new(),
            include_callers: false,
        });
    }
    Some(card)
}
