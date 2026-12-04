use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

use crate::adapters::auto_distill::wrap_antigravity_command_for_distill;
use crate::adapters::subagent_brief::build_subagent_brief;
use crate::adapters::{
    HarnessAdapter, HookEvent, HookOutcome, InstallReport, InstallScope, ToolDecisionKind,
    quote_cmd_path, stage_global_binary,
};

pub struct AntigravityAdapter;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommonPayload {
    #[serde(default)]
    conversation_id: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    workspace_paths: Vec<String>,
    #[serde(default)]
    last_user_input: String,
    #[serde(default)]
    hook_event_name: String,
    #[serde(default)]
    invocation_num: usize,
    #[serde(default)]
    initial_num_steps: usize,
    #[serde(default)]
    tool_call: Option<ToolCallPayload>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    continuation_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolCallPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: Value,
}

impl AntigravityAdapter {
    fn resolve_cwd(p: &CommonPayload) -> PathBuf {
        if !p.cwd.trim().is_empty() {
            return PathBuf::from(&p.cwd);
        }
        if let Some(first) = p.workspace_paths.first()
            && !first.trim().is_empty()
        {
            return PathBuf::from(first);
        }
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }
}

impl HarnessAdapter for AntigravityAdapter {
    fn name(&self) -> &'static str {
        "antigravity"
    }

    fn parse_hook(&self, event_hint: &str, raw_json: &str) -> Result<HookEvent, String> {
        let p: CommonPayload = if raw_json.trim().is_empty() {
            serde_json::from_str("{}").map_err(|e| e.to_string())?
        } else {
            serde_json::from_str(raw_json)
                .map_err(|e| format!("invalid antigravity hook JSON: {e}"))?
        };
        let cwd = Self::resolve_cwd(&p);
        let conv = if p.conversation_id.is_empty() {
            "default".to_string()
        } else {
            p.conversation_id.clone()
        };

        let event_key = if !event_hint.is_empty() {
            event_hint.to_ascii_lowercase()
        } else {
            p.hook_event_name.to_ascii_lowercase()
        };

        match event_key.as_str() {
            "session-start" | "sessionstart" => Ok(HookEvent::SessionStart {
                conversation_id: conv,
                cwd,
            }),
            "pre-invocation" | "preinvocation" => Ok(HookEvent::PreInvocation {
                conversation_id: conv,
                cwd,
                last_user_input: p.last_user_input,
                invocation_num: p.invocation_num,
                initial_num_steps: p.initial_num_steps,
            }),
            "pre-tool-use" | "pretooluse" => {
                let tc = p.tool_call.unwrap_or(ToolCallPayload {
                    name: String::new(),
                    args: Value::Object(Default::default()),
                });
                Ok(HookEvent::PreToolUse {
                    conversation_id: conv,
                    cwd,
                    tool_name: tc.name,
                    args: tc.args,
                })
            }
            "post-tool-use" | "posttooluse" => {
                let tc = p.tool_call.unwrap_or(ToolCallPayload {
                    name: String::new(),
                    args: Value::Object(Default::default()),
                });
                Ok(HookEvent::PostToolUse {
                    conversation_id: conv,
                    cwd,
                    tool_name: tc.name,
                    args: tc.args,
                    error: p.error,
                })
            }
            "stop" => Ok(HookEvent::Stop {
                conversation_id: conv,
                cwd,
                continuation_active: p.continuation_active,
            }),
            other => Err(format!("unsupported Antigravity hook event '{other}'")),
        }
    }

    fn format_response(&self, event: &HookEvent, outcome: &HookOutcome) -> Result<String, String> {
        let val = match (event, outcome) {
            (
                HookEvent::SessionStart { .. } | HookEvent::PreInvocation { .. },
                HookOutcome::InjectSystemMessage(msg),
            ) => {
                json!({
                    "injectSteps": [
                        {
                            "systemMessage": {
                                "systemMessage": msg
                            }
                        }
                    ]
                })
            }
            (
                HookEvent::PreToolUse {
                    cwd,
                    tool_name,
                    args,
                    ..
                },
                HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Allow,
                    reason,
                },
            ) => {
                if let Some(wrapped_cmd) = wrap_antigravity_command_for_distill(tool_name, args) {
                    json!({
                        "decision": "allow",
                        "overwrite": {
                            "CommandLine": wrapped_cmd
                        }
                    })
                } else if let Some(brief) = build_subagent_brief(cwd, tool_name, args)
                    && let Some(orig_prompt) = args
                        .get("Prompt")
                        .or_else(|| args.get("prompt"))
                        .and_then(|v| v.as_str())
                {
                    let key = if args.get("Prompt").is_some() {
                        "Prompt"
                    } else {
                        "prompt"
                    };
                    json!({
                        "decision": "allow",
                        "overwrite": {
                            key: format!("{orig_prompt}\n\n{brief}")
                        }
                    })
                } else if let Some(r) = reason {
                    json!({ "decision": "allow", "reason": r })
                } else {
                    json!({ "decision": "allow" })
                }
            }
            (HookEvent::PreToolUse { .. }, HookOutcome::ToolDecision { decision, reason }) => {
                let dec_str = match decision {
                    ToolDecisionKind::Allow => "allow",
                    ToolDecisionKind::Deny => "deny",
                    ToolDecisionKind::Ask => "ask",
                };
                if let Some(r) = reason {
                    json!({ "decision": dec_str, "reason": r })
                } else {
                    json!({ "decision": dec_str })
                }
            }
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
        let plugin_dir = match scope {
            InstallScope::Workspace => workspace_root
                .join(".agents")
                .join("plugins")
                .join("remcards"),
            InstallScope::Global => dirs::home_dir()
                .ok_or_else(|| "unable to resolve home directory".to_string())?
                .join(".gemini")
                .join("config")
                .join("plugins")
                .join("remcards"),
        };

        let rules_dir = plugin_dir.join("rules");
        fs::create_dir_all(&rules_dir).map_err(|e| format!("failed creating plugin dir: {e}"))?;

        let effective_bin = match scope {
            InstallScope::Global => stage_global_binary(bin_path),
            InstallScope::Workspace => bin_path.to_path_buf(),
        };
        let (bin_str, quoted_bin) = quote_cmd_path(&effective_bin);

        let plugin_json_path = plugin_dir.join("plugin.json");
        let plugin_json = json!({
            "name": "remcards",
            "description": "AI-native context efficiency engine: live-hydrated code coordinates, surprisal memory, and distilled workflow execution.",
            "repository": "https://github.com/GekkoQuest/remcards"
        });
        fs::write(
            &plugin_json_path,
            serde_json::to_string_pretty(&plugin_json).unwrap(),
        )
        .map_err(|e| e.to_string())?;

        // Native Antigravity plugins MUST place hooks.json directly at the plugin root
        let hooks_json_path = plugin_dir.join("hooks.json");
        let hooks_json = json!({
            "remcards": {
                "SessionStart": [
                    {
                        "type": "command",
                        "command": format!("{quoted_bin} hook antigravity session-start"),
                        "timeout": 10
                    }
                ],
                "PreInvocation": [
                    {
                        "type": "command",
                        "command": format!("{quoted_bin} hook antigravity pre-invocation"),
                        "timeout": 10
                    }
                ],
                "PreToolUse": [
                    {
                        "matcher": "*",
                        "hooks": [
                            {
                                "type": "command",
                                "command": format!("{quoted_bin} hook antigravity pre-tool-use"),
                                "timeout": 10
                            }
                        ]
                    }
                ],
                "PostToolUse": [
                    {
                        "matcher": "*",
                        "hooks": [
                            {
                                "type": "command",
                                "command": format!("{quoted_bin} hook antigravity post-tool-use"),
                                "timeout": 10
                            }
                        ]
                    }
                ],
                "Stop": [
                    {
                        "type": "command",
                        "command": format!("{quoted_bin} hook antigravity stop"),
                        "timeout": 10
                    }
                ]
            }
        });
        fs::write(
            &hooks_json_path,
            serde_json::to_string_pretty(&hooks_json).unwrap(),
        )
        .map_err(|e| e.to_string())?;

        let mcp_json_path = plugin_dir.join("mcp_config.json");
        let mcp_json = json!({
            "mcpServers": {
                "remcards": {
                    "command": bin_str,
                    "args": ["mcp"]
                }
            }
        });
        fs::write(
            &mcp_json_path,
            serde_json::to_string_pretty(&mcp_json).unwrap(),
        )
        .map_err(|e| e.to_string())?;

        // Crisp ~85-token operational rule covering live maps, rem_recall, rem_run, and subagent delegation
        let agents_md_path = rules_dir.join("AGENTS.md");
        let agents_md = "\
# remcards
- `[rem:...]` blocks give live code coordinates (`@` line ranges/callers), repo invariants (`!`), and traps (`X`). Jump directly to cited lines instead of full-file scans.
- Before reading unfamiliar files >200 lines or scanning directories, call `rem_recall` (`path: \"<file-or-dir>\"` or `path: \"<file> :: <sym> +callers\"`) for exact symbol line ranges.
- Use `rem_run` for test/build/lint/grep commands to get compressed output; use `rem_save` only for non-obvious invariants or traps.
- Subagents: Antigravity's `research` subagent has no MCP tools; prefer `self` when subagents need `rem_recall`/`rem_run`, or cite exact target file paths in the brief so `remcards` pre-hydrates `@` coordinates.
";
        fs::write(&agents_md_path, agents_md).map_err(|e| e.to_string())?;

        Ok(InstallReport {
            adapter: self.name().to_string(),
            target_dir: plugin_dir,
            files_written: vec![
                plugin_json_path,
                hooks_json_path,
                mcp_json_path,
                agents_md_path,
            ],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_antigravity_camel_case_contracts() {
        let adapter = AntigravityAdapter;
        let ev = adapter
            .parse_hook(
                "pre-invocation",
                r#"{"conversationId":"c1","cwd":".","lastUserInput":"fix auth","invocationNum":1,"initialNumSteps":4}"#,
            )
            .unwrap();
        let resp = adapter
            .format_response(
                &ev,
                &HookOutcome::InjectSystemMessage("[rem:auth]\n! test".into()),
            )
            .unwrap();
        let parsed: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(
            parsed["injectSteps"][0]["systemMessage"]["systemMessage"],
            "[rem:auth]\n! test"
        );

        let noop = adapter.format_response(&ev, &HookOutcome::NoOp).unwrap();
        assert_eq!(noop, "{}");

        // PreToolUse run_command rewrite via Antigravity `overwrite`
        let pre_cmd = adapter
            .parse_hook(
                "pre-tool-use",
                r#"{"conversationId":"c1","cwd":".","toolCall":{"name":"run_command","args":{"CommandLine":"cargo test -p auth"}}}"#,
            )
            .unwrap();
        let cmd_resp = adapter
            .format_response(
                &pre_cmd,
                &HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Allow,
                    reason: None,
                },
            )
            .unwrap();
        let cmd_val: Value = serde_json::from_str(&cmd_resp).unwrap();
        assert_eq!(cmd_val["decision"], "allow");
        assert!(
            cmd_val["overwrite"]["CommandLine"]
                .as_str()
                .unwrap()
                .contains(" run --cmd -- 'cargo test -p auth'")
        );

        // Denied run_command must stay denied and never emit `overwrite`
        let deny_resp = adapter
            .format_response(
                &pre_cmd,
                &HookOutcome::ToolDecision {
                    decision: ToolDecisionKind::Deny,
                    reason: Some("blocked".into()),
                },
            )
            .unwrap();
        let deny_val: Value = serde_json::from_str(&deny_resp).unwrap();
        assert_eq!(deny_val["decision"], "deny");
        assert!(deny_val.get("overwrite").is_none());
    }
}
