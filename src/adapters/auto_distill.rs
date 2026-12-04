use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetShell {
    /// POSIX `sh`/`bash` (Claude Code on all platforms; Antigravity on Linux/macOS).
    PosixBash,
    /// Windows PowerShell 5.1 (Antigravity `run_command` on Windows).
    PowerShell,
}

/// Automatically wraps standalone, high-noise Bash commands (tests, builds, lints, git diffs/greps)
/// in `remcards run --cmd -- '...'` for Claude Code's `PreToolUse` `updatedInput`.
/// Opt out anytime with `REMCARDS_NO_AUTO_DISTILL=1`.
pub fn wrap_claude_bash_for_distill(tool_name: &str, args: &Value) -> Option<Value> {
    if is_auto_distill_disabled() || !tool_name.eq_ignore_ascii_case("bash") {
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
    if !should_auto_distill_command(cmd, TargetShell::PosixBash) {
        return None;
    }
    let wrapped = wrap_command_for_shell(cmd, TargetShell::PosixBash);
    let mut updated = args.clone();
    if let Some(obj) = updated.as_object_mut() {
        obj.insert("command".to_string(), Value::String(wrapped));
        Some(updated)
    } else {
        None
    }
}

/// Automatically wraps standalone, high-noise Antigravity `run_command` calls in
/// `remcards run --cmd -- '...'` for `PreToolUse` `overwrite: { "CommandLine": ... }`.
/// Opt out anytime with `REMCARDS_NO_AUTO_DISTILL=1`.
pub fn wrap_antigravity_command_for_distill(tool_name: &str, args: &Value) -> Option<String> {
    if is_auto_distill_disabled() || !tool_name.eq_ignore_ascii_case("run_command") {
        return None;
    }
    if args
        .get("IsDaemon")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return None;
    }
    let cmd = args.get("CommandLine").and_then(|v| v.as_str())?.trim();
    let shell = if cfg!(windows) {
        TargetShell::PowerShell
    } else {
        TargetShell::PosixBash
    };
    if !should_auto_distill_command(cmd, shell) {
        return None;
    }
    Some(wrap_command_for_shell(cmd, shell))
}

fn is_auto_distill_disabled() -> bool {
    std::env::var("REMCARDS_NO_AUTO_DISTILL").ok().as_deref() == Some("1")
}

pub fn should_auto_distill_command(cmd: &str, shell: TargetShell) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || trimmed.len() > 500 {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    // Never double-wrap remcards itself
    if low.starts_with("remcards ")
        || low.starts_with("\"remcards\"")
        || low.starts_with("'remcards'")
        || low.starts_with("& ")
        || low.contains("remcards.exe ")
        || low.contains("remcards run ")
    {
        return false;
    }
    // Reject commands with unquoted pipes, redirections, chaining, subshells, or newlines
    if has_unquoted_shell_control(trimmed) {
        return false;
    }
    if shell == TargetShell::PowerShell && is_powershell_script_like(trimmed, &low) {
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
    // Skip already-compact git flags (`git log --oneline`, `git status -s`, `git diff --stat`)
    // so we never truncate concise listings and force a follow-up raw log read!
    if low.starts_with("git ")
        && low.split_whitespace().any(|t| {
            matches!(
                t,
                "--oneline" | "--short" | "-s" | "--porcelain" | "--name-only" | "--name-status"
            )
        })
    {
        return false;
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

fn is_powershell_script_like(cmd: &str, low: &str) -> bool {
    cmd.contains('$')
        || cmd.contains('{')
        || cmd.contains('}')
        || cmd.contains("@(")
        || low.contains("foreach-object")
        || low.contains("where-object")
        || low.contains("select-object")
        || low.contains("select-string")
        || low.contains("get-childitem")
        || low.contains("write-output")
}

pub fn wrap_command_for_shell(cmd: &str, shell: TargetShell) -> String {
    let bin_raw = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "remcards".to_string());

    match shell {
        TargetShell::PosixBash => {
            let bin = if cfg!(windows) {
                bin_raw.replace('\\', "/")
            } else {
                bin_raw
            };
            format!(
                "{} run --cmd -- {}",
                posix_single_quote(&bin),
                posix_single_quote(cmd)
            )
        }
        TargetShell::PowerShell => {
            format!(
                "& {} run --cmd -- {}",
                powershell_single_quote(&bin_raw),
                powershell_single_quote(cmd)
            )
        }
    }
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

pub fn posix_single_quote(s: &str) -> String {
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

pub fn powershell_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("''");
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
    use serde_json::json;

    #[test]
    fn antigravity_rewrites_safe_commands_and_skips_powershell_scripts_and_daemons() {
        let rewritten = wrap_antigravity_command_for_distill(
            "run_command",
            &json!({"CommandLine": "cargo test -p auth", "WaitMsBeforeAsync": 5000}),
        )
        .expect("safe cargo test must be rewritten");
        assert!(rewritten.contains(" run --cmd -- 'cargo test -p auth'"));

        // PowerShell pipelines / script blocks / cmdlets must NEVER be rewritten
        assert!(
            wrap_antigravity_command_for_distill(
                "run_command",
                &json!({"CommandLine": "Get-ChildItem DboClient -Recurse | Select-String foo"})
            )
            .is_none()
        );
        assert!(
            wrap_antigravity_command_for_distill(
                "run_command",
                &json!({"CommandLine": "$env:PATH = 'foo'; cargo test"})
            )
            .is_none()
        );

        // Background/daemon commands must NEVER be rewritten
        assert!(
            wrap_antigravity_command_for_distill(
                "run_command",
                &json!({"CommandLine": "cargo test", "IsDaemon": true})
            )
            .is_none()
        );

        // Already-compact git listings must NOT be wrapped/elided
        assert!(
            wrap_antigravity_command_for_distill(
                "run_command",
                &json!({"CommandLine": "git log -n 80 --oneline"})
            )
            .is_none()
        );
        assert!(
            wrap_antigravity_command_for_distill(
                "run_command",
                &json!({"CommandLine": "git status -s"})
            )
            .is_none()
        );

        // PowerShell single-quote escaping doubles embedded single quotes
        assert_eq!(powershell_single_quote("it's ok"), "'it''s ok'");
    }
}
