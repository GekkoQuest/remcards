use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

use crate::deck::estimate_tokens;

pub const DEFAULT_DISTILL_BUDGET: usize = 250;

#[derive(Debug, Error)]
pub enum DistillError {
    #[error("failed spawning command '{cmd}': {source}")]
    Spawn {
        cmd: String,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DistillFamily {
    Cargo,
    JsTs,
    Pytest,
    Go,
    Git,
    Generic,
}

impl DistillFamily {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::JsTs => "jsts",
            Self::Pytest => "pytest",
            Self::Go => "go",
            Self::Git => "git",
            Self::Generic => "generic",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistilledOutput {
    pub command: String,
    pub exit_code: i32,
    pub family: DistillFamily,
    pub distilled: String,
    pub raw_tokens: usize,
    pub distilled_tokens: usize,
    pub saved_tokens: usize,
    pub raw_log_path: Option<String>,
    pub first_error: Option<String>,
}

pub fn strip_ansi(input: &str) -> String {
    static ANSI_RE: OnceLock<Regex> = OnceLock::new();
    let re = ANSI_RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").unwrap());
    re.replace_all(input, "").into_owned()
}

pub fn detect_family(cmd: &str, combined_clean: &str) -> DistillFamily {
    let low_cmd = cmd.to_ascii_lowercase();
    if low_cmd.contains("cargo") || combined_clean.contains("test result: ") {
        DistillFamily::Cargo
    } else if low_cmd.contains("pytest")
        || low_cmd.contains("ruff")
        || low_cmd.contains("mypy")
        || combined_clean.contains("=== FAILURES ===")
        || combined_clean.contains("short test summary info")
    {
        DistillFamily::Pytest
    } else if low_cmd.contains("vitest")
        || low_cmd.contains("jest")
        || low_cmd.contains("pnpm")
        || low_cmd.contains("npm ")
        || low_cmd.contains("yarn ")
        || low_cmd.contains("tsc")
        || low_cmd.contains("eslint")
        || combined_clean.contains("error TS")
    {
        DistillFamily::JsTs
    } else if low_cmd.starts_with("go ")
        || low_cmd.contains(" go ")
        || combined_clean.contains("--- FAIL:")
    {
        DistillFamily::Go
    } else if low_cmd.starts_with("git ") || low_cmd.contains(" git ") {
        DistillFamily::Git
    } else {
        DistillFamily::Generic
    }
}

/// Runs a shell command in `cwd`, persists raw stdout+stderr if `log_dir` is given,
/// and returns a compact lossless-signal distilled summary within `budget_tokens`.
pub fn run_and_distill(
    cmd: &str,
    cwd: &Path,
    log_dir: Option<&Path>,
    budget_tokens: usize,
) -> Result<DistilledOutput, DistillError> {
    let output = if cfg!(windows) {
        Command::new("cmd")
            .args(["/C", cmd])
            .current_dir(cwd)
            .output()
    } else {
        Command::new("sh")
            .args(["-c", cmd])
            .current_dir(cwd)
            .output()
    }
    .map_err(|source| DistillError::Spawn {
        cmd: cmd.to_string(),
        source,
    })?;

    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    let saved_log: Option<PathBuf> = log_dir.and_then(|dir| {
        let _ = fs::create_dir_all(dir);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = dir.join(format!("run-{ts}.log"));
        let mut full = String::new();
        full.push_str(&format!("$ {cmd}\n[exit: {exit_code}]\n"));
        if !stdout.is_empty() {
            full.push_str("--- stdout ---\n");
            full.push_str(&stdout);
            if !stdout.ends_with('\n') {
                full.push('\n');
            }
        }
        if !stderr.is_empty() {
            full.push_str("--- stderr ---\n");
            full.push_str(&stderr);
        }
        fs::write(&path, full).ok().map(|()| path)
    });

    Ok(distill_output(
        cmd,
        exit_code,
        &stdout,
        &stderr,
        budget_tokens,
        saved_log.as_deref(),
    ))
}

pub fn distill_output(
    cmd: &str,
    exit_code: i32,
    stdout: &str,
    stderr: &str,
    budget_tokens: usize,
    raw_log_path: Option<&Path>,
) -> DistilledOutput {
    let combined_raw = if stderr.is_empty() {
        stdout.to_string()
    } else if stdout.is_empty() {
        stderr.to_string()
    } else {
        format!("{stdout}\n{stderr}")
    };
    let clean = strip_ansi(&combined_raw);
    let raw_tokens = estimate_tokens(&combined_raw);
    let family = detect_family(cmd, &clean);

    let (mut kept_lines, first_error) = match family {
        DistillFamily::Cargo => distill_cargo(&clean, exit_code),
        DistillFamily::JsTs => distill_jsts(&clean, exit_code),
        DistillFamily::Pytest => distill_pytest(&clean, exit_code),
        DistillFamily::Go => distill_go(&clean, exit_code),
        DistillFamily::Git => distill_git(&clean, budget_tokens),
        DistillFamily::Generic => distill_generic(&clean, exit_code),
    };

    if kept_lines.is_empty() {
        if exit_code == 0 {
            kept_lines.push("OK (exit 0)".to_string());
        } else {
            kept_lines.push(format!("FAILED (exit {exit_code}) with no captured output"));
        }
    }

    let raw_line_count = clean.lines().count();
    let header = if exit_code == 0 {
        format!("[rem_run OK | {} | exit 0]", family.as_str())
    } else {
        format!("[rem_run FAIL | {} | exit {}]", family.as_str(), exit_code)
    };

    let mut result_lines = vec![header];
    let mut used = estimate_tokens(&result_lines[0]);
    let mut truncated = false;

    for line in kept_lines {
        let cost = estimate_tokens(&line);
        if used + cost > budget_tokens {
            truncated = true;
            break;
        }
        result_lines.push(line);
        used += cost;
    }

    let raw_log_str = raw_log_path.map(|p| p.display().to_string());
    if truncated || (exit_code != 0 && raw_tokens > budget_tokens) {
        if let Some(p) = &raw_log_str {
            result_lines.push(format!("[full log: {p} ({raw_line_count} lines)]"));
        } else if truncated {
            result_lines.push(format!("[truncated; {raw_line_count} raw lines]"));
        }
    }

    let distilled = result_lines.join("\n");
    let distilled_tokens = estimate_tokens(&distilled);
    let saved_tokens = raw_tokens.saturating_sub(distilled_tokens);

    DistilledOutput {
        command: cmd.to_string(),
        exit_code,
        family,
        distilled,
        raw_tokens,
        distilled_tokens,
        saved_tokens,
        raw_log_path: raw_log_str,
        first_error,
    }
}

fn distill_cargo(clean: &str, exit_code: i32) -> (Vec<String>, Option<String>) {
    let lines: Vec<&str> = clean.lines().collect();
    let mut out = Vec::new();
    let mut first_err: Option<String> = None;
    let mut in_failure_block = false;
    let mut in_diag_block = 0usize;
    let mut summary_lines = Vec::new();

    for line in &lines {
        let t = line.trim();
        if t.is_empty() {
            if in_diag_block > 0 {
                in_diag_block = 0;
            }
            continue;
        }
        // Drop noisy build & passing lines
        if t.starts_with("Compiling ")
            || t.starts_with("Downloading ")
            || t.starts_with("Downloaded ")
            || t.starts_with("Checking ")
            || t.starts_with("Updating ")
            || t.starts_with("Blocking ")
            || t.starts_with("Running unittests ")
            || t.starts_with("Running tests/")
            || t.starts_with("Doc-tests ")
            || (t.starts_with("test ") && t.ends_with("... ok"))
            || t.starts_with("running ") && t.ends_with(" tests")
        {
            continue;
        }

        if t.starts_with("test result:") {
            summary_lines.push(t.to_string());
            continue;
        }

        // Compiler errors / warnings
        if t.starts_with("error[") || t.starts_with("error:") {
            if first_err.is_none() {
                first_err = Some(t.to_string());
            }
            out.push(t.to_string());
            in_diag_block = 5;
            continue;
        }
        if in_diag_block > 0 {
            if t.starts_with("--> ")
                || t.contains('^')
                || t.starts_with('|')
                || t.contains('|')
                || t.starts_with("= ")
                || t.starts_with("help:")
                || t.starts_with("note:")
            {
                out.push(line.trim_end().to_string());
            }
            in_diag_block -= 1;
            continue;
        }

        // Failing test blocks
        if t.starts_with("---- ") && t.ends_with(" stdout ----") {
            in_failure_block = true;
            out.push(t.to_string());
            continue;
        }
        if t == "failures:" {
            in_failure_block = false;
            continue;
        }
        if in_failure_block {
            if t.starts_with("note: run with `RUST_BACKTRACE") {
                continue;
            }
            if first_err.is_none() && (t.contains("panicked at") || t.contains("assertion")) {
                first_err = Some(t.to_string());
            }
            out.push(line.trim_end().to_string());
            continue;
        }
        if t.starts_with("test ") && t.ends_with("... FAILED") {
            if first_err.is_none() {
                first_err = Some(t.to_string());
            }
            out.push(t.to_string());
        }
    }

    if exit_code == 0 && out.is_empty() {
        if !summary_lines.is_empty() {
            out.extend(summary_lines);
        } else if let Some(fin) = lines
            .iter()
            .rev()
            .find(|l| l.trim().starts_with("Finished "))
        {
            out.push(fin.trim().to_string());
        }
    } else {
        out.extend(summary_lines);
    }

    (out, first_err)
}

fn distill_jsts(clean: &str, exit_code: i32) -> (Vec<String>, Option<String>) {
    let mut out = Vec::new();
    let mut first_err: Option<String> = None;
    let mut summaries = Vec::new();

    for line in clean.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        // Drop passing checkmarks & node_modules frames
        if t.starts_with('✓')
            || t.starts_with("PASS ")
            || t.starts_with("RUN ")
            || (t.starts_with("at ") && t.contains("node_modules"))
        {
            continue;
        }
        // TypeScript diagnostics
        if t.contains("error TS")
            || t.starts_with("FAIL ")
            || t.starts_with("× ")
            || t.starts_with("✕ ")
            || t.starts_with("● ")
        {
            if first_err.is_none() {
                first_err = Some(t.to_string());
            }
            out.push(t.to_string());
            continue;
        }
        // Assertions & diffs
        if t.starts_with("AssertionError")
            || t.starts_with("TypeError:")
            || t.starts_with("ReferenceError:")
            || t.starts_with("Error:")
            || t.starts_with("Expected")
            || t.starts_with("Received")
            || t.starts_with("- Expected")
            || t.starts_with("+ Received")
            || t.starts_with("❯ ")
            || (t.starts_with("at ") && !t.contains("node_modules"))
        {
            if first_err.is_none() && (t.contains("Error") || t.starts_with("FAIL")) {
                first_err = Some(t.to_string());
            }
            out.push(t.to_string());
            continue;
        }
        // Summary lines
        if t.starts_with("Test Files ")
            || t.starts_with("Tests ")
            || t.starts_with("Test Suites:")
            || t.starts_with("Found ") && t.contains("error")
        {
            summaries.push(t.to_string());
        }
    }

    if exit_code == 0 && out.is_empty() {
        out.extend(summaries);
    } else {
        out.extend(summaries);
        if out.is_empty() && exit_code != 0 {
            return distill_generic(clean, exit_code);
        }
    }

    (out, first_err)
}

fn distill_pytest(clean: &str, exit_code: i32) -> (Vec<String>, Option<String>) {
    let mut out = Vec::new();
    let mut first_err: Option<String> = None;
    let mut summary: Option<String> = None;

    for line in clean.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with("collected ")
            || t.starts_with("platform ")
            || t.starts_with("rootdir:")
            || t.starts_with("plugins:")
        {
            continue;
        }
        if t.starts_with("FAILED ")
            || t.starts_with("ERROR ")
            || t.starts_with("E       ")
            || t.starts_with("E   ")
            || t.starts_with("> ")
            || (t.contains(".py:")
                && (t.contains("Error") || t.contains("assert") || t.contains("in ")))
        {
            if first_err.is_none() && (t.starts_with("FAILED ") || t.starts_with("E   ")) {
                first_err = Some(t.to_string());
            }
            out.push(t.to_string());
            continue;
        }
        if (t.starts_with("===") || t.contains(" passed"))
            && (t.contains("passed") || t.contains("failed") || t.contains("error"))
            && !t.contains("test session starts")
        {
            summary = Some(t.trim_matches('=').trim().to_string());
        }
    }

    if let Some(s) = summary {
        out.push(s);
    }
    if out.is_empty() && exit_code != 0 {
        return distill_generic(clean, exit_code);
    }
    (out, first_err)
}

fn distill_go(clean: &str, exit_code: i32) -> (Vec<String>, Option<String>) {
    let mut out = Vec::new();
    let mut first_err: Option<String> = None;
    let mut in_fail = false;

    for line in clean.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("ok\t") || t.starts_with("ok ") || t.starts_with("?   ") {
            continue;
        }
        if t.starts_with("--- FAIL:") || t.starts_with("FAIL\t") || t.starts_with("FAIL ") {
            in_fail = true;
            if first_err.is_none() {
                first_err = Some(t.to_string());
            }
            out.push(t.to_string());
            continue;
        }
        if t.starts_with("--- PASS:") || t.starts_with("=== RUN") {
            in_fail = false;
            continue;
        }
        if in_fail || t.contains(".go:") {
            if first_err.is_none() && t.contains(".go:") {
                first_err = Some(t.to_string());
            }
            out.push(t.to_string());
        }
    }

    if exit_code == 0 && out.is_empty() {
        let ok_count = clean
            .lines()
            .filter(|l| l.starts_with("ok\t") || l.starts_with("ok "))
            .count();
        if ok_count > 0 {
            out.push(format!("OK ({ok_count} package(s) passed)"));
        }
    }
    (out, first_err)
}

fn distill_git(clean: &str, budget_tokens: usize) -> (Vec<String>, Option<String>) {
    if estimate_tokens(clean) <= budget_tokens {
        return (clean.lines().map(|l| l.to_string()).collect(), None);
    }
    let mut out = Vec::new();
    for line in clean.lines() {
        if line.starts_with("diff --git ")
            || line.starts_with("@@ ")
            || line.starts_with("+++ ")
            || line.starts_with("--- ")
        {
            out.push(line.to_string());
        } else if (line.starts_with('+') || line.starts_with('-'))
            && !line.starts_with("+++")
            && !line.starts_with("---")
        {
            let trimmed = line[1..].trim();
            if trimmed.starts_with("pub ")
                || trimmed.starts_with("fn ")
                || trimmed.starts_with("export ")
                || trimmed.starts_with("function ")
                || trimmed.starts_with("def ")
                || trimmed.starts_with("class ")
                || trimmed.starts_with("struct ")
            {
                out.push(line.to_string());
            }
        }
    }
    if out.is_empty() {
        return distill_generic(clean, 0);
    }
    (out, None)
}

fn distill_generic(clean: &str, exit_code: i32) -> (Vec<String>, Option<String>) {
    // Collapse consecutive duplicate lines
    let mut collapsed: Vec<String> = Vec::new();
    let mut prev: Option<&str> = None;
    let mut repeat = 0usize;

    for raw in clean.lines() {
        let t = raw.trim_end();
        if t.trim().is_empty() {
            continue;
        }
        if prev == Some(t) {
            repeat += 1;
            continue;
        }
        if repeat > 0
            && let Some(last) = collapsed.last_mut()
        {
            last.push_str(&format!(" [x{}]", repeat + 1));
            repeat = 0;
        }
        collapsed.push(t.to_string());
        prev = Some(t);
    }
    if repeat > 0
        && let Some(last) = collapsed.last_mut()
    {
        last.push_str(&format!(" [x{}]", repeat + 1));
    }

    let mut first_err: Option<String> = None;
    let mut error_lines = Vec::new();
    for line in &collapsed {
        let low = line.to_ascii_lowercase();
        if low.contains("error")
            || low.contains("fail")
            || low.contains("panic")
            || low.contains("exception")
            || low.contains("fatal")
        {
            if first_err.is_none() {
                first_err = Some(line.trim().to_string());
            }
            error_lines.push(line.clone());
        }
    }

    if exit_code != 0 && !error_lines.is_empty() {
        return (error_lines, first_err);
    }
    if collapsed.len() <= 20 {
        return (collapsed, first_err);
    }

    let mut out = Vec::new();
    out.extend(collapsed.iter().take(6).cloned());
    out.push(format!("... ({} lines elided) ...", collapsed.len() - 12));
    out.extend(collapsed.iter().rev().take(6).rev().cloned());
    (out, first_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distills_noisy_cargo_failure_by_over_80_percent() {
        let mut raw = String::new();
        for i in 0..80 {
            raw.push_str(&format!("   Compiling crate_{i} v0.1.{i}\n"));
        }
        raw.push_str("    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.24s\n");
        raw.push_str("     Running unittests src/lib.rs (target/debug/deps/auth-abc)\n");
        raw.push_str("running 60 tests\n");
        for i in 0..59 {
            raw.push_str(&format!("test auth::tests::case_{i} ... ok\n"));
        }
        raw.push_str("test auth::tests::rotate_race ... FAILED\n\n");
        raw.push_str("failures:\n\n");
        raw.push_str("---- auth::tests::rotate_race stdout ----\n");
        raw.push_str("thread 'auth::tests::rotate_race' panicked at src/auth/jwt.rs:91:9:\n");
        raw.push_str("assertion `left == right` failed\n  left: 401\n right: 200\n");
        raw.push_str(
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n",
        );
        raw.push_str("test result: FAILED. 59 passed; 1 failed; 0 ignored; 0 measured\n");

        let d = distill_output("cargo test -p auth", 101, &raw, "", 250, None);
        assert_eq!(d.family, DistillFamily::Cargo);
        assert!(d.distilled.contains("rotate_race"));
        assert!(d.distilled.contains("src/auth/jwt.rs:91:9"));
        assert!(d.distilled.contains("left: 401"));
        assert!(!d.distilled.contains("Compiling crate_40"));
        assert!(!d.distilled.contains("case_30 ... ok"));
        assert!(
            d.saved_tokens * 100 / d.raw_tokens >= 80,
            "expected >=80% reduction, got raw={} distilled={}",
            d.raw_tokens,
            d.distilled_tokens
        );
    }
}
