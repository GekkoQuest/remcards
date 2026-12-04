use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

use crate::adapters::{
    HarnessAdapter, HookEvent, HookOutcome, InstallReport, InstallScope, ToolDecisionKind,
    load_or_init_json, quote_cmd_path, stage_global_binary, upsert_hook_group,
    upsert_mcp_server_json,
};

pub struct GeminiCliAdapter;

#[derive(Debug, Deserialize)]
struct GeminiCliPayload {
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
}

impl HarnessAdapter for GeminiCliAdapter {
    fn name(&self) -> &'static str {
        "gemini-cli"
    }

    fn parse_hook(&self, event_hint: &str, raw_json: &str) -> Result<HookEvent, String> {
        let p: GeminiCliPayload = if raw_json.trim().is_empty() {
            serde_json::from_str("{}").map_err(|e| e.to_string())?
        } else {
            serde_json::from_str(raw_json)
                .map_err(|e| format!("invalid Gemini CLI hook JSON: {e}"))?
        };
        let cwd = if p.cwd.trim().is_empty() {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        } else {
            PathBuf::from(&p.cwd)
        };
        let conv = if p.session_id.is_empty() {
            "gemini-default".to_string()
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
            "before-agent" | "beforeagent" | "pre-invocation" => Ok(HookEvent::PreInvocation {
                conversation_id: conv,
                cwd,
                last_user_input: p.prompt,
                invocation_num: 1,
                initial_num_steps: 0,
            }),
            "before-tool" | "beforetool" | "pre-tool-use" => Ok(HookEvent::PreToolUse {
                conversation_id: conv,
                cwd,
                tool_name: p.tool_name,
                args: p.tool_input,
            }),
            "after-tool" | "aftertool" | "post-tool-use" => {
                let err = p.error.clone().or_else(|| {
                    p.tool_response
                        .get("error")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                });
                Ok(HookEvent::PostToolUse {
                    conversation_id: conv,
                    cwd,
                    tool_name: p.tool_name,
                    args: p.tool_input,
                    error: err,
                })
            }
            "after-agent" | "afteragent" | "session-end" | "stop" => Ok(HookEvent::Stop {
                conversation_id: conv,
                cwd,
                continuation_active: false,
            }),
            other => Err(format!("unsupported Gemini CLI hook event '{other}'")),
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
                    "hookEventName": "BeforeAgent",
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
                "decision": "deny",
                "reason": reason.clone().unwrap_or_else(|| "Blocked by remcards guard.".into())
            }),
            (
                HookEvent::PreToolUse { .. },
                HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Ask,
                    reason,
                },
            ) => json!({
                "decision": "ask",
                "reason": reason.clone().unwrap_or_else(|| "Confirm remcards guard.".into())
            }),
            (HookEvent::PreToolUse { .. }, _) => json!({ "decision": "allow" }),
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
        let settings_dir = match scope {
            InstallScope::Workspace => workspace_root.join(".gemini"),
            InstallScope::Global => home.join(".gemini"),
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
                "matcher": "*",
                "hooks": [{
                    "name": "remcards-session-start",
                    "type": "command",
                    "command": format!("{quoted_bin} hook gemini-cli session-start"),
                    "timeout": 10000
                }]
            }),
        );
        upsert_hook_group(
            &mut settings,
            "BeforeAgent",
            json!({
                "matcher": "*",
                "hooks": [{
                    "name": "remcards-before-agent",
                    "type": "command",
                    "command": format!("{quoted_bin} hook gemini-cli before-agent"),
                    "timeout": 10000
                }]
            }),
        );
        upsert_hook_group(
            &mut settings,
            "BeforeTool",
            json!({
                "matcher": "*",
                "hooks": [{
                    "name": "remcards-before-tool",
                    "type": "command",
                    "command": format!("{quoted_bin} hook gemini-cli before-tool"),
                    "timeout": 10000
                }]
            }),
        );
        upsert_hook_group(
            &mut settings,
            "AfterTool",
            json!({
                "matcher": "*",
                "hooks": [{
                    "name": "remcards-after-tool",
                    "type": "command",
                    "command": format!("{quoted_bin} hook gemini-cli after-tool"),
                    "timeout": 10000
                }]
            }),
        );
        upsert_hook_group(
            &mut settings,
            "AfterAgent",
            json!({
                "matcher": "*",
                "hooks": [{
                    "name": "remcards-after-agent",
                    "type": "command",
                    "command": format!("{quoted_bin} hook gemini-cli after-agent"),
                    "timeout": 10000
                }]
            }),
        );

        fs::write(
            &settings_path,
            serde_json::to_string_pretty(&settings).unwrap(),
        )
        .map_err(|e| e.to_string())?;
        upsert_mcp_server_json(&settings_path, &bin_str)?;

        Ok(InstallReport {
            adapter: self.name().to_string(),
            target_dir: settings_dir,
            files_written: vec![settings_path],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn gemini_cli_install_merges_hooks_and_mcp_in_settings_json() {
        let adapter = GeminiCliAdapter;
        let tmp = TempDir::new().unwrap();
        adapter
            .install(InstallScope::Workspace, tmp.path(), Path::new("remcards"))
            .unwrap();
        let settings: Value = serde_json::from_str(
            &fs::read_to_string(tmp.path().join(".gemini/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(settings["mcpServers"]["remcards"]["command"], "remcards");
        assert!(settings["hooks"]["BeforeAgent"].is_array());
        assert!(settings["hooks"]["BeforeTool"].is_array());
    }
}
