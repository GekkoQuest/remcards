use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use crate::anchor::compute_anchor;
use crate::deck::layer::{LOCAL_DECK_FILE, REPO_DECK_FILE, load_single_deck};
use crate::deck::parser::parse_slice;
use crate::deck::{
    Card, CardKind, CardSource, Deck, DeckPaths, DeckTier, SliceSpec, Triggers, estimate_tokens,
    find_repo_root, load_merged_deck, normalize_rel_path, validate_card_body_budget,
    validate_card_id, write_deck_atomic,
};
use crate::distill::{DEFAULT_DISTILL_BUDGET, run_and_distill};
use crate::hydrate::{hydrate_card_slices, hydrate_slice};
use crate::router::scorer::render_card_capsule;
use crate::router::{RouteQuery, route_deck};
use crate::state::{
    MetricEvent, WorkingSet, append_metric, load_active_workspace, now_unix_secs, runs_log_dir,
};

/// Resolves the target workspace for MCP calls.
/// Priority: explicit `cwd` arg -> repo containing `default_cwd` -> hook-recorded `active_workspace.txt` -> `default_cwd`.
fn resolve_mcp_repo_root(args: &Value, default_cwd: &Path) -> PathBuf {
    if let Some(explicit) = args
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return find_repo_root(Path::new(explicit));
    }
    let from_default = find_repo_root(default_cwd);
    let default_is_repo = from_default.join(".git").exists()
        || from_default.join(REPO_DECK_FILE).exists()
        || from_default.join(LOCAL_DECK_FILE).exists();
    if default_is_repo {
        return from_default;
    }
    if let Some(active) = load_active_workspace() {
        return find_repo_root(&active);
    }
    from_default
}

/// Ultra-compact 3-tool MCP schema (<240 tokens combined standing context cost).
pub fn tools_list_schema() -> Value {
    json!({
        "tools": [
            {
                "name": "rem_recall",
                "description": "Recall cards or live @ slice",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "path": { "type": "string" }
                    }
                }
            },
            {
                "name": "rem_save",
                "description": "Save <=200t card (!/X/>)",
                "inputSchema": {
                    "type": "object",
                    "required": ["id", "body"],
                    "properties": {
                        "id": { "type": "string" },
                        "body": { "type": "string" },
                        "when": { "type": "string" },
                        "slices": { "type": "string" },
                        "scope": { "type": "string" }
                    }
                }
            },
            {
                "name": "rem_run",
                "description": "Run workflow/cmd, distill log",
                "inputSchema": {
                    "type": "object",
                    "required": ["target"],
                    "properties": {
                        "target": { "type": "string" }
                    }
                }
            }
        ]
    })
}

pub fn run_stdio_server(default_cwd: PathBuf) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line_res in stdin.lock().lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {err}") }
                });
                writeln!(out, "{resp}")?;
                out.flush()?;
                continue;
            }
        };

        if let Some(resp) = handle_jsonrpc(&req, &default_cwd) {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }
    Ok(())
}

pub fn handle_jsonrpc(req: &Value, cwd: &Path) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications (no id) require no response per JSON-RPC 2.0
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap();

    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": client_ver,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "remcards",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))
        }
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": tools_list_schema()
        })),
        "tools/call" => {
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let (text, is_error) = match tool_name {
                "rem_recall" => exec_rem_recall(&args, cwd),
                "rem_save" => exec_rem_save(&args, cwd),
                "rem_run" => exec_rem_run(&args, cwd),
                other => (format!("Unknown tool '{other}'"), true),
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error
                }
            }))
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not found: {other}") }
        })),
    }
}

pub fn exec_rem_recall(args: &Value, cwd: &Path) -> (String, bool) {
    let repo_root = resolve_mcp_repo_root(args, cwd);
    let loaded = match load_merged_deck(&repo_root) {
        Ok(l) => l,
        Err(e) => return (format!("Deck load error: {e}"), true),
    };
    let budget = args
        .get("budget")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(300);

    // Direct live slice syntax in `path` (e.g. `src/auth/jwt.rs :: rotate_refresh_token +callers`)
    if let Some(raw_p) = args.get("path").and_then(|v| v.as_str())
        && (raw_p.contains("::") || raw_p.contains("+callers"))
        && let Ok(spec) = parse_slice(raw_p, 1)
    {
        let hydrated = hydrate_slice(&spec, &repo_root, 20);
        append_metric(
            &repo_root,
            &MetricEvent::Recall {
                ts: now_unix_secs(),
                query: format!("slice:{raw_p}"),
                returned_cards: 1,
                tokens: estimate_tokens(&hydrated.rendered),
            },
        );
        return (hydrated.rendered, false);
    }

    // Direct card fetch by ID (or exact card ID passed as `query`)
    let direct_id = args
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            args.get("query")
                .and_then(|v| v.as_str())
                .filter(|q| loaded.merged.cards.contains_key(*q))
        });
    if let Some(id) = direct_id {
        if let Some(card) = loaded.merged.cards.get(id) {
            let slices = hydrate_card_slices(card, &repo_root, budget / 2);
            let rendered = render_card_capsule(card, &slices);
            append_metric(
                &repo_root,
                &MetricEvent::Recall {
                    ts: now_unix_secs(),
                    query: format!("id:{id}"),
                    returned_cards: 1,
                    tokens: estimate_tokens(&rendered),
                },
            );
            return (rendered, false);
        } else {
            return (format!("Card '{id}' not found."), false);
        }
    }

    // Direct live symbol/caller slice projection when `path` + (`symbols` or `callers`) are passed without a text query
    let path_arg = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(normalize_rel_path);
    let symbols_arg: Vec<String> = args
        .get("symbols")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let include_callers = args
        .get("callers")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let query_str = args
        .get("query")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let cmd_str = args
        .get("cmd")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let err_str = args
        .get("error")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    if let Some(p) = &path_arg
        && query_str.is_none()
        && cmd_str.is_none()
        && err_str.is_none()
        && (!symbols_arg.is_empty() || include_callers)
    {
        let spec = SliceSpec {
            path: p.clone(),
            symbols: symbols_arg,
            include_callers,
        };
        let hydrated = hydrate_slice(&spec, &repo_root, 20);
        append_metric(
            &repo_root,
            &MetricEvent::Recall {
                ts: now_unix_secs(),
                query: format!("slice:{p}"),
                returned_cards: 1,
                tokens: estimate_tokens(&hydrated.rendered),
            },
        );
        return (hydrated.rendered, false);
    }

    let bare_path_lookup =
        path_arg.is_some() && query_str.is_none() && cmd_str.is_none() && err_str.is_none();

    let rq = RouteQuery {
        prompt: query_str.clone(),
        paths: path_arg.iter().cloned().collect(),
        commands: cmd_str.into_iter().collect(),
        errors: err_str.into_iter().collect(),
        turn_budget: budget,
        session_remaining_budget: budget,
        min_threshold: 2.0,
        enable_cold_map: true,
        cold_map_mode: crate::hydrate::ColdMapMode::ExplicitRecall,
        ..RouteQuery::default()
    };

    let res = route_deck(&loaded.merged, &repo_root, &rq);
    let mut payload = res.rendered_payload;
    let mut returned_cards = res.selected.len() + usize::from(res.cold_map.is_some());

    // Bare existing file lookup (or file-scoped recall with no matching deck cards):
    // always project live structural symbol ranges instead of returning "No matching cards."
    if let Some(p) = &path_arg {
        let abs = repo_root.join(p);
        if abs.is_file() && (bare_path_lookup || payload.is_empty()) {
            let spec = SliceSpec {
                path: p.clone(),
                symbols: symbols_arg,
                include_callers,
            };
            let hydrated = hydrate_slice(&spec, &repo_root, 20);
            if !hydrated.rendered.is_empty() {
                if payload.is_empty() {
                    payload = hydrated.rendered;
                    returned_cards = 1;
                } else if !payload.contains(&format!("@ {p}")) {
                    payload.push_str("\n\n");
                    payload.push_str(&hydrated.rendered);
                    returned_cards += 1;
                }
            }
        } else if abs.is_dir()
            && payload.is_empty()
            && let Some(dir_map) = render_compact_dir_map(&repo_root, p, 24)
        {
            payload = dir_map;
            returned_cards = 1;
        }
    }

    let final_tokens = estimate_tokens(&payload);
    append_metric(
        &repo_root,
        &MetricEvent::Recall {
            ts: now_unix_secs(),
            query: query_str
                .or_else(|| path_arg.map(|p| format!("path:{p}")))
                .unwrap_or_else(|| "structured".to_string()),
            returned_cards,
            tokens: final_tokens,
        },
    );

    if payload.is_empty() {
        ("No matching cards.".to_string(), false)
    } else {
        (payload, false)
    }
}

fn render_compact_dir_map(repo_root: &Path, rel_dir: &str, max_entries: usize) -> Option<String> {
    let abs = repo_root.join(rel_dir);
    let entries = std::fs::read_dir(&abs).ok()?;
    let mut files: Vec<String> = Vec::new();
    let mut dirs: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".git" | "node_modules" | "target" | "build" | "__pycache__" | ".venv" | "dist"
        ) {
            continue;
        }
        if entry.path().is_dir() {
            dirs.push(format!("{name}/"));
        } else {
            files.push(name);
        }
    }
    dirs.sort();
    files.sort();
    let mut all = dirs;
    all.extend(files);
    if all.is_empty() {
        return None;
    }
    let total = all.len();
    let mut out = format!("[rem:dir-map]\n@ {}/\n", rel_dir.trim_end_matches('/'));
    for item in all.iter().take(max_entries) {
        out.push_str("  ");
        out.push_str(item);
        out.push('\n');
    }
    if total > max_entries {
        out.push_str(&format!("  ... (+{} more entries)\n", total - max_entries));
    }
    Some(out.trim_end().to_string())
}

pub fn exec_rem_save(args: &Value, cwd: &Path) -> (String, bool) {
    let repo_root = resolve_mcp_repo_root(args, cwd);
    let Some(id) = args.get("id").and_then(|v| v.as_str()).map(str::trim) else {
        return ("Missing required field 'id'.".to_string(), true);
    };
    if let Err(msg) = validate_card_id(id) {
        return (msg, true);
    }
    let Some(body) = args.get("body").and_then(|v| v.as_str()).map(str::trim) else {
        return ("Missing required field 'body'.".to_string(), true);
    };
    if body.is_empty() {
        return ("Card body cannot be empty.".to_string(), true);
    }

    let (tokens, warn_large) = match validate_card_body_budget(id, body) {
        Ok(v) => v,
        Err(e) => return (e.to_string(), true),
    };

    let kind = args
        .get("kind")
        .and_then(|v| v.as_str())
        .and_then(CardKind::parse)
        .unwrap_or(CardKind::Workflow);

    let scope = args
        .get("scope")
        .and_then(|v| v.as_str())
        .unwrap_or("local");
    let tier = match scope {
        "repo" => DeckTier::Repo,
        "global" => DeckTier::Global,
        _ => DeckTier::Local,
    };

    let mut card = Card::new(id, kind, body);
    card.tier = tier;
    card.source = CardSource::Agent;
    let mut triggers = Triggers {
        paths: json_str_list(args, "paths")
            .into_iter()
            .map(|p| normalize_rel_path(&p))
            .collect(),
        cmd: args
            .get("cmd")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string()),
        err: args
            .get("err")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string()),
        ask: json_str_list(args, "ask")
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .collect(),
        always: false,
    };

    // Parse compact `when` string (supports full deck syntax `paths="..." | ask="..."` OR bare comma keywords)
    if let Some(when_str) = args
        .get("when")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if when_str.contains('=') || when_str == "always" {
            let synthetic = format!("@card {id} [workflow]\nwhen: {when_str}\n---\n! stub\n");
            if let Ok(parsed_deck) = crate::deck::parse_deck(&synthetic, tier)
                && let Some(pc) = parsed_deck.cards.get(id)
            {
                triggers = pc.triggers.clone();
            }
        } else {
            for kw in when_str.split(',') {
                let kw = kw.trim().to_ascii_lowercase();
                if !kw.is_empty() {
                    triggers.ask.push(kw);
                }
            }
        }
    }
    card.triggers = triggers;

    for slice_raw in json_str_list_delimited(args, "slices", '\n') {
        if let Ok(spec) = parse_slice(&slice_raw, 1) {
            card.slices.push(spec);
        }
    }

    // Auto-compute SHA-256 anchors from explicit `anchors` OR inferred from `slices`
    let mut anchor_warnings = Vec::new();
    let explicit_anchors = json_str_list(args, "anchors");
    if !explicit_anchors.is_empty() {
        for a_raw in explicit_anchors {
            let (path, sym) = if let Some((p, s)) = a_raw.split_once("::") {
                (normalize_rel_path(p), Some(s.trim()))
            } else {
                (normalize_rel_path(&a_raw), None)
            };
            match compute_anchor(&repo_root, &path, sym) {
                Ok(a) => card.anchors.push(a),
                Err(e) => anchor_warnings.push(e.to_string()),
            }
        }
    } else {
        for s in &card.slices {
            if let Some(first_sym) = s.symbols.first() {
                if let Ok(a) = compute_anchor(&repo_root, &s.path, Some(first_sym)) {
                    card.anchors.push(a);
                }
            } else if let Ok(a) = compute_anchor(&repo_root, &s.path, None) {
                card.anchors.push(a);
            }
        }
    }

    let paths = DeckPaths::for_repo(&repo_root);
    let target_path = paths.path_for_tier(tier);
    let mut deck = match load_single_deck(target_path, tier) {
        Ok(Some(d)) => d,
        Ok(None) => Deck::default(),
        Err(e) => return (format!("Failed loading target deck: {e}"), true),
    };
    deck.insert(card);

    if let Err(e) = write_deck_atomic(target_path, &deck) {
        return (format!("Failed writing deck: {e}"), true);
    }

    append_metric(
        &repo_root,
        &MetricEvent::Save {
            ts: now_unix_secs(),
            card_id: id.to_string(),
            scope: tier.as_str().to_string(),
            tokens,
        },
    );

    let mut msg = format!(
        "Saved card '{id}' ({tokens}t) to {}",
        target_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("deck")
    );
    if warn_large {
        msg.push_str(" [note: >120t, consider trimming]");
    }
    if !anchor_warnings.is_empty() {
        msg.push_str(&format!(
            " [anchor warnings: {}]",
            anchor_warnings.join("; ")
        ));
    }
    (msg, false)
}

pub fn exec_rem_run(args: &Value, cwd: &Path) -> (String, bool) {
    let repo_root = resolve_mcp_repo_root(args, cwd);
    let budget = args
        .get("budget")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_DISTILL_BUDGET);

    let cmd = if let Some(target) = args
        .get("target")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // Auto-resolve: if `target` matches a named workflow in the deck, run that; else run raw shell command
        if let Ok(loaded) = load_merged_deck(&repo_root)
            && let Some((_, wf)) = loaded.merged.find_workflow(target)
        {
            wf.command
                .split("  #")
                .next()
                .unwrap_or(&wf.command)
                .trim()
                .to_string()
        } else {
            target.to_string()
        }
    } else if let Some(wf_name) = args
        .get("workflow")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        let loaded = match load_merged_deck(&repo_root) {
            Ok(l) => l,
            Err(e) => return (format!("Deck load error: {e}"), true),
        };
        let Some((_, wf)) = loaded.merged.find_workflow(wf_name) else {
            return (
                format!(
                    "Workflow '{wf_name}' not found in deck (define `> {wf_name}: <cmd>` or pass `target`)."
                ),
                true,
            );
        };
        wf.command
            .split("  #")
            .next()
            .unwrap_or(&wf.command)
            .trim()
            .to_string()
    } else if let Some(raw_cmd) = args
        .get("cmd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        raw_cmd.trim().to_string()
    } else {
        return (
            "Provide 'target' (named workflow or shell command).".to_string(),
            true,
        );
    };

    let log_dir = runs_log_dir(&repo_root);
    match run_and_distill(&cmd, &repo_root, Some(&log_dir), budget) {
        Ok(res) => {
            append_metric(
                &repo_root,
                &MetricEvent::DistillRun {
                    ts: now_unix_secs(),
                    command: cmd.clone(),
                    raw_tokens: res.raw_tokens,
                    distilled_tokens: res.distilled_tokens,
                    saved_tokens: res.saved_tokens,
                    exit_code: res.exit_code,
                },
            );
            let mut ws = WorkingSet::load(&repo_root);
            let is_zero_match_search = res.family == crate::distill::DistillFamily::Search
                && res.exit_code == 1
                && res.first_error.is_none();
            if res.exit_code != 0 && !is_zero_match_search {
                let err_line = res
                    .first_error
                    .clone()
                    .unwrap_or_else(|| format!("exit {}", res.exit_code));
                ws.last_failure = Some(format!("`{cmd}` -> {err_line}"));
            } else if res.exit_code == 0 {
                ws.last_failure = None;
            }
            ws.save(&repo_root);

            (res.distilled, false)
        }
        Err(e) => (e.to_string(), true),
    }
}

fn json_str_list(args: &Value, key: &str) -> Vec<String> {
    json_str_list_delimited(args, key, ',')
}

fn json_str_list_delimited(args: &Value, key: &str, delim: char) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => s
            .split(delim)
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::record_active_workspace;
    use tempfile::TempDir;

    #[test]
    fn mcp_tools_schema_stays_under_240_tokens() {
        let schema_str = serde_json::to_string(&tools_list_schema()).unwrap();
        let tokens = estimate_tokens(&schema_str);
        assert!(
            tokens < 240,
            "MCP tools/list schema exceeded 240-token budget: {tokens} tokens\n{schema_str}"
        );
    }

    #[test]
    fn global_mcp_resolves_hook_active_workspace_when_spawned_outside_repo() {
        let tmp = TempDir::new().unwrap();
        let fake_home = tmp.path().join("remhome");
        let plugin_cwd = tmp.path().join("global_plugin_dir");
        let repo = tmp.path().join("real_project");
        std::fs::create_dir_all(&plugin_cwd).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        unsafe {
            std::env::set_var("REMCARDS_HOME", &fake_home);
        }
        record_active_workspace(&repo);

        let resolved = resolve_mcp_repo_root(&json!({}), &plugin_cwd);
        assert_eq!(resolved, find_repo_root(&repo));

        unsafe {
            std::env::remove_var("REMCARDS_HOME");
        }
    }

    #[test]
    fn rem_recall_bare_existing_file_returns_live_slice_on_zero_card_repo() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("src/launcher.cpp"),
            "struct UiFile { const char* path; };\n\
             const UiFile kUiFiles[] = { {\"index.html\"} };\n\
             void SaveSessionToken(const std::string& token)\n\
             {\n\
                 return;\n\
             }\n",
        )
        .unwrap();

        let (out, is_err) = exec_rem_recall(&json!({"path": "src/launcher.cpp"}), repo);
        assert!(!is_err);
        assert!(
            out.contains("@ src/launcher.cpp"),
            "expected live slice for bare path, got: {out}"
        );
        assert!(
            out.contains("kUiFiles"),
            "expected kUiFiles in slice: {out}"
        );
        assert!(
            out.contains("SaveSessionToken"),
            "expected SaveSessionToken in slice: {out}"
        );
    }

    #[test]
    fn rem_recall_bare_existing_file_merges_with_matching_deck_card() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join(".remcards.deck"),
            "@card auth-rules [subsystem]\nwhen: paths=\"src/**\"\n---\n! Always validate expiry.\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/auth.rs"),
            "pub fn verify_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
        )
        .unwrap();

        let (out, is_err) = exec_rem_recall(&json!({"path": "src/auth.rs"}), repo);
        assert!(!is_err);
        assert!(
            out.contains("Always validate expiry"),
            "missing card: {out}"
        );
        assert!(
            out.contains("@ src/auth.rs") && out.contains("verify_token"),
            "missing live slice: {out}"
        );
    }
}
