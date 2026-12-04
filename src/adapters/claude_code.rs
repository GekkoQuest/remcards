use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

use crate::adapters::{
    HarnessAdapter, HookEvent, HookOutcome, InstallReport, InstallScope, ToolDecisionKind,
    load_or_init_json, quote_cmd_path, stage_global_binary, upsert_hook_group,
    upsert_mcp_server_json,
};

pub struct ClaudeCodeAdapter;

#[derive(Debug, Deserialize)]
struct ClaudePayload {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    hook_event_name: String,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
    #[serde(default)]
    tool_response: Value,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    stop_hook_active: bool,
}

impl ClaudeCodeAdapter {
    fn extract_error(p: &ClaudePayload) -> Option<String> {
        if let Some(e) = &p.error
            && !e.trim().is_empty()
        {
            return Some(e.clone());
        }
        if let Some(e) = p.tool_response.get("error").and_then(|v| v.as_str())
            && !e.trim().is_empty()
        {
            return Some(e.to_string());
        }
        if p.tool_response.get("is_error").and_then(|v| v.as_bool()) == Some(true)
            && let Some(s) = p.tool_response.get("stderr").and_then(|v| v.as_str())
        {
            return Some(s.to_string());
        }
        None
    }
}

impl HarnessAdapter for ClaudeCodeAdapter {
    fn name(&self) -> &'static str {
        "claude-code"
    }

    fn parse_hook(&self, event_hint: &str, raw_json: &str) -> Result<HookEvent, String> {
        let p: ClaudePayload = if raw_json.trim().is_empty() {
            serde_json::from_str("{}").map_err(|e| e.to_string())?
        } else {
            serde_json::from_str(raw_json)
                .map_err(|e| format!("invalid Claude Code hook JSON: {e}"))?
        };
        let cwd = if p.cwd.trim().is_empty() {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        } else {
            PathBuf::from(&p.cwd)
        };
        let conv = if p.session_id.is_empty() {
            "claude-default".to_string()
        } else {
            p.session_id.clone()
        };
        let key = if !event_hint.is_empty() {
            event_hint.to_ascii_lowercase()
        } else {
            p.hook_event_name.to_ascii_lowercase()
        };

        match key.as_str() {
            "session-start" | "sessionstart" => Ok(HookEvent::SessionStart {
                conversation_id: conv,
                cwd,
            }),
            "user-prompt-submit" | "userpromptsubmit" | "pre-invocation" => {
                Ok(HookEvent::PreInvocation {
                    conversation_id: conv,
                    cwd,
                    last_user_input: p.prompt,
                    invocation_num: 1,
                    initial_num_steps: 0,
                })
            }
            "pre-tool-use" | "pretooluse" => Ok(HookEvent::PreToolUse {
                conversation_id: conv,
                cwd,
                tool_name: p.tool_name,
                args: p.tool_input,
            }),
            "post-tool-use" | "posttooluse" => {
                let err = Self::extract_error(&p);
                Ok(HookEvent::PostToolUse {
                    conversation_id: conv,
                    cwd,
                    tool_name: p.tool_name,
                    args: p.tool_input,
                    error: err,
                })
            }
            "stop" => Ok(HookEvent::Stop {
                conversation_id: conv,
                cwd,
                continuation_active: p.stop_hook_active,
            }),
            other => Err(format!("unsupported Claude Code hook event '{other}'")),
        }
    }

    fn format_response(&self, event: &HookEvent, outcome: &HookOutcome) -> Result<String, String> {
        let val = match (event, outcome) {
            (HookEvent::SessionStart { .. }, HookOutcome::InjectSystemMessage(msg)) => json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": msg
                }
            }),
            (HookEvent::PreInvocation { .. }, HookOutcome::InjectSystemMessage(msg)) => json!({
                "hookSpecificOutput": {
                    "hookEventName": "UserPromptSubmit",
                    "additionalContext": msg
                }
            }),
            (
                HookEvent::PreToolUse { .. },
                HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Deny,
                    reason,
                },
            ) => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason.clone().unwrap_or_else(|| "Blocked by remcards guard.".into())
                }
            }),
            (
                HookEvent::PreToolUse { .. },
                HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Ask,
                    reason,
                },
            ) => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "ask",
                    "permissionDecisionReason": reason.clone().unwrap_or_else(|| "Confirm remcards guard.".into())
                }
            }),
            (
                HookEvent::PreToolUse {
                    tool_name, args, ..
                },
                HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Allow,
                    ..
                },
            ) => {
                if let Some(updated_input) = wrap_bash_for_distill(tool_name, args) {
                    json!({
                        "hookSpecificOutput": {
                            "hookEventName": "PreToolUse",
                            "permissionDecision": "allow",
                            "updatedInput": updated_input
                        }
                    })
                } else {
                    json!({})
                }
            }
            _ => json!({}),
        };
        serde_json::to_string(&val).map_err(|e| e.to_string())
    }

    fn install(
        &self,
        scope: InstallScope,
        workspace_root: &Path,
        bin_path: &Path,
    ) -> Result<InstallReport, String> {
        let home =
            dirs::home_dir().ok_or_else(|| "unable to resolve home directory".to_string())?;
        let (settings_dir, mcp_path) = match scope {
            InstallScope::Workspace => (
                workspace_root.join(".claude"),
                workspace_root.join(".mcp.json"),
            ),
            InstallScope::Global => (home.join(".claude"), home.join(".claude.json")),
        };
        fs::create_dir_all(&settings_dir).map_err(|e| e.to_string())?;

        let effective_bin = match scope {
            InstallScope::Global => stage_global_binary(bin_path),
            InstallScope::Workspace => bin_path.to_path_buf(),
        };
        let (bin_str, quoted_bin) = quote_cmd_path(&effective_bin);

        let settings_path = settings_dir.join("settings.json");
        let mut settings = load_or_init_json(&settings_path);

        upsert_hook_group(
            &mut settings,
            "SessionStart",
            json!({
                "hooks": [{
                    "type": "command",
                    "command": format!("{quoted_bin} hook claude-code session-start")
                }]
            }),
        );
        upsert_hook_group(
            &mut settings,
            "UserPromptSubmit",
            json!({
                "hooks": [{
                    "type": "command",
                    "command": format!("{quoted_bin} hook claude-code user-prompt-submit")
                }]
            }),
        );
        upsert_hook_group(
            &mut settings,
            "PreToolUse",
            json!({
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": format!("{quoted_bin} hook claude-code pre-tool-use")
                }]
            }),
        );
        upsert_hook_group(
            &mut settings,
            "PostToolUse",
            json!({
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": format!("{quoted_bin} hook claude-code post-tool-use")
                }]
            }),
        );
        upsert_hook_group(
            &mut settings,
            "Stop",
            json!({
                "hooks": [{
                    "type": "command",
                    "command": format!("{quoted_bin} hook claude-code stop")
                }]
            }),
        );

        fs::write(
            &settings_path,
            serde_json::to_string_pretty(&settings).unwrap(),
        )
        .map_err(|e| e.to_string())?;
        upsert_mcp_server_json(&mcp_path, &bin_str)?;

        Ok(InstallReport {
            adapter: self.name().to_string(),
            target_dir: settings_dir,
            files_written: vec![settings_path, mcp_path],
        })
    }
}

/// Automatically wraps standalone, high-noise Bash commands (tests, builds, lints, git diffs/greps)
/// in `remcards run --cmd -- '...'` so Claude Code gets 93-96% log distillation without relying
/// on the model choosing `rem_run`. Opt out anytime with `REMCARDS_NO_AUTO_DISTILL=1`.
pub fn wrap_bash_for_distill(tool_name: &str, args: &Value) -> Option<Value> {
    if std::env::var("REMCARDS_NO_AUTO_DISTILL").ok().as_deref() == Some("1") {
        return None;
    }
    if !tool_name.eq_ignore_ascii_case("bash") {
        return None;
    }
    if args
        .get("run_in_background")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return None;
    }
    let cmd = args.get("command").and_then(|v| v.as_str())?.trim();
    if !should_auto_distill_bash(cmd) {
        return None;
    }

    let bin = std::env::current_exe()
        .ok()
        .map(|p| {
            let s = p.to_string_lossy().to_string();
            if cfg!(windows) {
                s.replace('\\', "/")
            } else {
                s
            }
        })
        .unwrap_or_else(|| "remcards".to_string());

    let wrapped = format!(
        "{} run --cmd -- {}",
        posix_single_quote(&bin),
        posix_single_quote(cmd)
    );
    let mut updated = args.clone();
    if let Some(obj) = updated.as_object_mut() {
        obj.insert("command".to_string(), Value::String(wrapped));
        Some(updated)
    } else {
        None
    }
}

pub fn should_auto_distill_bash(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || trimmed.len() > 500 {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    // Never double-wrap remcards itself
    if low.starts_with("remcards ")
        || low.starts_with("\"remcards\"")
        || low.starts_with("'remcards'")
        || low.contains("remcards.exe ")
        || low.contains("remcards run ")
    {
        return false;
    }
    // Reject commands with unquoted pipes, redirections, chaining, subshells, or newlines
    if has_unquoted_shell_control(trimmed) {
        return false;
    }
    // Reject interactive / watch / dev server modes
    for tok in low.split_whitespace() {
        if matches!(
            tok,
            "--watch" | "-w" | "--interactive" | "-i" | "--pdb" | "--ui" | "dev" | "serve"
        ) {
            return false;
        }
    }

    // Strict allowlist of high-noise, non-interactive build/test/lint/git/search commands
    const PREFIXES: &[&str] = &[
        "cargo test",
        "cargo check",
        "cargo clippy",
        "cargo build",
        "cargo nextest",
        "pytest",
        "python -m pytest",
        "python3 -m pytest",
        "uv run pytest",
        "ruff check",
        "mypy ",
        "vitest",
        "jest",
        "tsc",
        "eslint",
        "npx vitest",
        "npx jest",
        "npx tsc",
        "npx eslint",
        "pnpm test",
        "pnpm run test",
        "pnpm lint",
        "pnpm run lint",
        "pnpm build",
        "pnpm run build",
        "pnpm typecheck",
        "npm test",
        "npm run test",
        "npm run build",
        "npm run lint",
        "yarn test",
        "yarn build",
        "yarn lint",
        "bun test",
        "go test",
        "go build",
        "go vet",
        "git diff",
        "git log",
        "git status",
        "git show",
        "git grep",
        "git ls-files",
    ];
    PREFIXES.iter().any(|p| {
        if p.ends_with(' ') {
            low.starts_with(p)
        } else {
            low == *p || low.starts_with(&format!("{p} "))
        }
    })
}

fn has_unquoted_shell_control(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut esc = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            return true;
        }
        if esc {
            esc = false;
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_double = false;
            } else if b == b'`' || (b == b'$' && bytes.get(i + 1) == Some(&b'(')) {
                return true;
            }
            i += 1;
            continue;
        }
        match b {
            b'\\' => esc = true,
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'|' | b'>' | b'<' | b';' | b'&' | b'`' => return true,
            b'$' if bytes.get(i + 1) == Some(&b'(') => return true,
            _ => {}
        }
        i += 1;
    }
    in_single || in_double
}

fn posix_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn claude_code_hook_formats_and_non_destructive_install() {
        let adapter = ClaudeCodeAdapter;
        let ev = adapter
            .parse_hook(
                "user-prompt-submit",
                r#"{"session_id":"s1","cwd":".","prompt":"fix auth"}"#,
            )
            .unwrap();
        let resp = adapter
            .format_response(&ev, &HookOutcome::InjectSystemMessage("[rem:auth]".into()))
            .unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
        assert_eq!(v["hookSpecificOutput"]["additionalContext"], "[rem:auth]");

        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join(".claude")).unwrap();
        fs::write(
            tmp.path().join(".claude/settings.json"),
            r#"{"theme":"dark","hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo custom"}]}]}}"#,
        )
        .unwrap();

        adapter
            .install(InstallScope::Workspace, tmp.path(), Path::new("remcards"))
            .unwrap();
        // Install twice to ensure idempotency (no duplicate hooks!)
        adapter
            .install(InstallScope::Workspace, tmp.path(), Path::new("remcards"))
            .unwrap();

        let merged: Value = serde_json::from_str(
            &fs::read_to_string(tmp.path().join(".claude/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(merged["theme"], "dark");
        assert_eq!(merged["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);

        let mcp: Value =
            serde_json::from_str(&fs::read_to_string(tmp.path().join(".mcp.json")).unwrap())
                .unwrap();
        assert_eq!(mcp["mcpServers"]["remcards"]["args"][0], "mcp");
    }

    #[test]
    fn claude_code_pre_tool_use_auto_wraps_safe_noisy_bash_and_skips_unsafe_or_denied() {
        let adapter = ClaudeCodeAdapter;

        // 1. Safe noisy test command gets rewritten via updatedInput while preserving extra fields
        let ev = adapter
            .parse_hook(
                "pre-tool-use",
                r#"{"session_id":"s1","cwd":".","tool_name":"Bash","tool_input":{"command":"cargo test -p auth","timeout":30000}}"#,
            )
            .unwrap();
        let resp = adapter
            .format_response(
                &ev,
                &HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Allow,
                    reason: None,
                },
            )
            .unwrap();
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "allow");
        let rewritten = v["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap();
        assert!(rewritten.contains(" run --cmd -- 'cargo test -p auth'"));
        assert_eq!(v["hookSpecificOutput"]["updatedInput"]["timeout"], 30000);

        // 2. Quoted alternation inside git grep is allowed & rewritten safely
        assert!(should_auto_distill_bash(
            r#"git grep -n "foo|bar" src/auth"#
        ));

        // 3. Piped, chained, watch-mode, already-wrapped, or non-noisy commands are NOT rewritten
        assert!(!should_auto_distill_bash("cargo test | head -n 20"));
        assert!(!should_auto_distill_bash("cargo test && git status"));
        assert!(!should_auto_distill_bash("vitest --watch"));
        assert!(!should_auto_distill_bash("remcards run --cmd 'cargo test'"));
        assert!(!should_auto_distill_bash("cat src/main.rs"));

        // 4. Denied commands ALWAYS stay denied (never rewritten!)
        let deny_resp = adapter
            .format_response(
                &ev,
                &HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Deny,
                    reason: Some("Blocked by guard".into()),
                },
            )
            .unwrap();
        let dv: Value = serde_json::from_str(&deny_resp).unwrap();
        assert_eq!(dv["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(dv["hookSpecificOutput"].get("updatedInput").is_none());
    }
}
