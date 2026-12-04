use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

use crate::adapters::{
    HarnessAdapter, HookEvent, HookOutcome, InstallReport, InstallScope, ToolDecisionKind,
    load_or_init_json, quote_cmd_path, stage_global_binary, upsert_hook_group,
};

pub struct CodexAdapter;

#[derive(Debug, Deserialize)]
struct CodexPayload {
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
    error: Option<String>,
}

impl HarnessAdapter for CodexAdapter {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn parse_hook(&self, event_hint: &str, raw_json: &str) -> Result<HookEvent, String> {
        let p: CodexPayload = if raw_json.trim().is_empty() {
            serde_json::from_str("{}").map_err(|e| e.to_string())?
        } else {
            serde_json::from_str(raw_json)
                .map_err(|e| format!("invalid Codex CLI hook JSON: {e}"))?
        };
        let cwd = if p.cwd.trim().is_empty() {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        } else {
            PathBuf::from(&p.cwd)
        };
        let conv = if p.session_id.is_empty() {
            "codex-default".to_string()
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
            "post-tool-use" | "posttooluse" => Ok(HookEvent::PostToolUse {
                conversation_id: conv,
                cwd,
                tool_name: p.tool_name,
                args: p.tool_input,
                error: p.error,
            }),
            "stop" => Ok(HookEvent::Stop {
                conversation_id: conv,
                cwd,
                continuation_active: false,
            }),
            other => Err(format!("unsupported Codex CLI hook event '{other}'")),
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
        let codex_dir = match scope {
            InstallScope::Workspace => workspace_root.join(".codex"),
            InstallScope::Global => std::env::var("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home.join(".codex")),
        };
        fs::create_dir_all(&codex_dir).map_err(|e| e.to_string())?;

        let effective_bin = match scope {
            InstallScope::Global => stage_global_binary(bin_path),
            InstallScope::Workspace => bin_path.to_path_buf(),
        };
        let (bin_str, quoted_bin) = quote_cmd_path(&effective_bin);

        // 1. Non-destructive merge into hooks.json
        let hooks_path = codex_dir.join("hooks.json");
        let mut hooks = load_or_init_json(&hooks_path);
        upsert_hook_group(
            &mut hooks,
            "SessionStart",
            json!({
                "hooks": [{
                    "type": "command",
                    "command": format!("{quoted_bin} hook codex session-start")
                }]
            }),
        );
        upsert_hook_group(
            &mut hooks,
            "UserPromptSubmit",
            json!({
                "hooks": [{
                    "type": "command",
                    "command": format!("{quoted_bin} hook codex user-prompt-submit")
                }]
            }),
        );
        upsert_hook_group(
            &mut hooks,
            "PreToolUse",
            json!({
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": format!("{quoted_bin} hook codex pre-tool-use")
                }]
            }),
        );
        upsert_hook_group(
            &mut hooks,
            "PostToolUse",
            json!({
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": format!("{quoted_bin} hook codex post-tool-use")
                }]
            }),
        );
        upsert_hook_group(
            &mut hooks,
            "Stop",
            json!({
                "hooks": [{
                    "type": "command",
                    "command": format!("{quoted_bin} hook codex stop")
                }]
            }),
        );
        fs::write(&hooks_path, serde_json::to_string_pretty(&hooks).unwrap())
            .map_err(|e| e.to_string())?;

        // 2. Non-destructive upsert of `[mcp_servers.remcards]` in config.toml
        let config_path = codex_dir.join("config.toml");
        upsert_codex_mcp_toml(&config_path, &bin_str)?;

        Ok(InstallReport {
            adapter: self.name().to_string(),
            target_dir: codex_dir,
            files_written: vec![hooks_path, config_path],
        })
    }
}

fn upsert_codex_mcp_toml(config_path: &Path, bin_str: &str) -> Result<(), String> {
    let existing = if config_path.exists() {
        fs::read_to_string(config_path).map_err(|e| e.to_string())?
    } else {
        String::new()
    };

    // Strip any existing `[mcp_servers.remcards]` section cleanly while keeping all other TOML intact
    let mut kept_lines: Vec<&str> = Vec::new();
    let mut skipping = false;
    for line in existing.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            if t == "[mcp_servers.remcards]" || t.starts_with("[mcp_servers.remcards.") {
                skipping = true;
                continue;
            } else {
                skipping = false;
            }
        }
        if !skipping {
            kept_lines.push(line);
        }
    }

    while kept_lines.last().is_some_and(|l| l.trim().is_empty()) {
        kept_lines.pop();
    }

    let escaped_bin = bin_str.replace('\\', "\\\\").replace('"', "\\\"");
    let block = format!("[mcp_servers.remcards]\ncommand = \"{escaped_bin}\"\nargs = [\"mcp\"]\n");

    let mut final_text = kept_lines.join("\n");
    if !final_text.is_empty() {
        final_text.push_str("\n\n");
    }
    final_text.push_str(&block);
    fs::write(config_path, final_text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn codex_install_preserves_existing_toml_and_updates_idempotently() {
        let adapter = CodexAdapter;
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join(".codex")).unwrap();
        fs::write(
            tmp.path().join(".codex/config.toml"),
            "model = \"gpt-5-codex\"\n\n[mcp_servers.other]\ncommand = \"other-mcp\"\n",
        )
        .unwrap();

        adapter
            .install(InstallScope::Workspace, tmp.path(), Path::new("remcards"))
            .unwrap();
        adapter
            .install(InstallScope::Workspace, tmp.path(), Path::new("remcards"))
            .unwrap();

        let toml = fs::read_to_string(tmp.path().join(".codex/config.toml")).unwrap();
        assert!(toml.contains("model = \"gpt-5-codex\""));
        assert!(toml.contains("[mcp_servers.other]"));
        assert_eq!(toml.matches("[mcp_servers.remcards]").count(), 1);

        let hooks: Value = serde_json::from_str(
            &fs::read_to_string(tmp.path().join(".codex/hooks.json")).unwrap(),
        )
        .unwrap();
        assert!(hooks["hooks"]["PreToolUse"].is_array());
    }
}
