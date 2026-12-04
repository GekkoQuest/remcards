use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::deck::layer::remcards_home_dir;
use crate::deck::model::hex_prefix;
use crate::deck::{Deck, estimate_tokens};

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn now_unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn repo_state_dir(repo_root: &Path) -> PathBuf {
    let canon = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let norm = canon
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(norm.as_bytes());
    let key = hex_prefix(&hasher.finalize(), 16);
    remcards_home_dir().join("state").join(key)
}

pub fn runs_log_dir(repo_root: &Path) -> PathBuf {
    repo_state_dir(repo_root).join("runs")
}

/// Records the most recently active repository root observed by lifecycle hooks so
/// globally installed MCP servers (spawned outside the project cwd) resolve the active workspace.
pub fn record_active_workspace(repo_root: &Path) {
    let path = remcards_home_dir()
        .join("state")
        .join("active_workspace.txt");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let text = repo_root.to_string_lossy();
    if fs::read_to_string(&path).ok().as_deref() != Some(text.as_ref()) {
        write_file_atomic(&path, &text);
    }
}

pub fn load_active_workspace() -> Option<PathBuf> {
    let path = remcards_home_dir()
        .join("state")
        .join("active_workspace.txt");
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    if p.exists() { Some(p) } else { None }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PendingSignals {
    pub paths: Vec<String>,
    pub commands: Vec<String>,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

impl PendingSignals {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
            && self.commands.is_empty()
            && self.errors.is_empty()
            && self.notes.is_empty()
    }

    pub fn push_unique(vec: &mut Vec<String>, val: String) {
        if !val.is_empty() && !vec.contains(&val) {
            if vec.len() >= 24 {
                vec.remove(0);
            }
            vec.push(val);
        }
    }

    pub fn clear(&mut self) {
        self.paths.clear();
        self.commands.clear();
        self.errors.clear();
        self.notes.clear();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadRecord {
    pub file_hash: String,
    pub ranges: Vec<(usize, usize)>,
    pub reads: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentError {
    pub tool: String,
    pub target: String,
    pub error: String,
    pub ts_ms: u128,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionState {
    pub conversation_id: String,
    /// Card ID -> rendered capsule hash already present in this session's KV prefix.
    pub injected_cards: HashMap<String, String>,
    /// File path -> file hash + line ranges already read in this session.
    pub read_ledger: HashMap<String, ReadRecord>,
    /// Large source files (>400L) whose compact `@` outline has already been injected once this session.
    #[serde(default)]
    pub outlined_files: HashSet<String>,
    pub last_user_input_hash: Option<String>,
    pub last_initial_num_steps: usize,
    pub tokens_injected_session: usize,
    pub pending_signals: PendingSignals,
    pub recent_errors: Vec<RecentError>,
    pub disproved: Vec<String>,
    pub correction_active: bool,
    pub needs_working_set_reinject: bool,
    pub updated_at_secs: u64,
}

impl SessionState {
    pub fn load(repo_root: &Path, conversation_id: &str) -> Self {
        let path = session_file_path(repo_root, conversation_id);
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(parsed) = serde_json::from_str::<SessionState>(&raw)
        {
            return parsed;
        }
        Self {
            conversation_id: conversation_id.to_string(),
            ..Self::default()
        }
    }

    pub fn save(&mut self, repo_root: &Path) {
        self.updated_at_secs = now_unix_secs();
        let path = session_file_path(repo_root, &self.conversation_id);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            write_file_atomic(&path, &json);
        }
    }

    /// Detects context compaction when `initial_num_steps` drops below previously observed step count.
    /// Clears trajectory dedup sets and flags Working-Set Card re-injection.
    pub fn check_compaction(&mut self, initial_num_steps: usize) -> bool {
        if initial_num_steps > 0
            && self.last_initial_num_steps > 2
            && initial_num_steps < self.last_initial_num_steps
        {
            self.injected_cards.clear();
            self.read_ledger.clear();
            self.outlined_files.clear();
            self.tokens_injected_session = 0;
            self.needs_working_set_reinject = true;
            self.last_initial_num_steps = initial_num_steps;
            return true;
        }
        if initial_num_steps > self.last_initial_num_steps {
            self.last_initial_num_steps = initial_num_steps;
        }
        false
    }

    pub fn record_read(&mut self, rel_path: &str, file_hash: &str, range: (usize, usize)) -> bool {
        let entry = self
            .read_ledger
            .entry(rel_path.to_string())
            .or_insert_with(|| ReadRecord {
                file_hash: file_hash.to_string(),
                ranges: Vec::new(),
                reads: 0,
            });
        if entry.file_hash != file_hash {
            // File changed since last read — reset ledger for this file
            entry.file_hash = file_hash.to_string();
            entry.ranges.clear();
            entry.reads = 1;
            entry.ranges.push(range);
            return false;
        }
        let redundant = entry
            .ranges
            .iter()
            .any(|(s, e)| *s <= range.0 && *e >= range.1);
        entry.reads += 1;
        if !redundant {
            entry.ranges.push(range);
        }
        redundant
    }

    pub fn record_error(&mut self, tool: &str, target: &str, error: &str) {
        if self.recent_errors.len() >= 8 {
            self.recent_errors.remove(0);
        }
        self.recent_errors.push(RecentError {
            tool: tool.to_string(),
            target: target.to_string(),
            error: error.chars().take(240).collect(),
            ts_ms: now_unix_millis(),
        });
    }
}

fn session_file_path(repo_root: &Path, conversation_id: &str) -> PathBuf {
    let safe_id: String = conversation_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let name = if safe_id.is_empty() {
        "default".to_string()
    } else {
        safe_id
    };
    repo_state_dir(repo_root)
        .join("sessions")
        .join(format!("{name}.json"))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkingSet {
    pub updated_at_secs: u64,
    pub dirty_files: Vec<String>,
    pub last_failure: Option<String>,
    pub disproved: Vec<String>,
}

impl WorkingSet {
    pub fn load(repo_root: &Path) -> Self {
        let path = repo_state_dir(repo_root).join("working_set.json");
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(parsed) = serde_json::from_str::<WorkingSet>(&raw)
        {
            return parsed;
        }
        Self::default()
    }

    pub fn save(&mut self, repo_root: &Path) {
        self.updated_at_secs = now_unix_secs();
        let path = repo_state_dir(repo_root).join("working_set.json");
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            write_file_atomic(&path, &json);
        }
    }

    pub fn refresh_git_dirty(&mut self, repo_root: &Path) {
        if !repo_root.join(".git").exists() {
            return;
        }
        let Ok(out) = Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(repo_root)
            .output()
        else {
            return;
        };
        if !out.status.success() {
            return;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        self.dirty_files = stdout
            .lines()
            .filter_map(|line| {
                if line.len() < 4 {
                    return None;
                }
                let status = line[..2].trim();
                let file = line[3..].trim();
                if file.is_empty() || file == ".remcards.local.deck" {
                    return None;
                }
                Some(format!("{file} ({status})"))
            })
            .take(8)
            .collect();
    }

    pub fn is_fresh_for_resume(&self, max_age_secs: u64) -> bool {
        if self.updated_at_secs == 0 {
            return false;
        }
        now_unix_secs().saturating_sub(self.updated_at_secs) <= max_age_secs
    }

    /// Renders a ~70-110 token compaction/resume working-set capsule.
    pub fn render_capsule(&self, reason: &str) -> Option<String> {
        if self.dirty_files.is_empty() && self.last_failure.is_none() && self.disproved.is_empty() {
            return None;
        }
        let mut lines = vec![format!("[rem:working-set | {reason}]")];
        if !self.dirty_files.is_empty() {
            lines.push(format!("dirty: {}", self.dirty_files.join(", ")));
        }
        if let Some(fail) = &self.last_failure {
            lines.push(format!("last-fail: {fail}"));
        }
        for d in self.disproved.iter().take(3) {
            lines.push(format!("X {d}"));
        }
        let rendered = lines.join("\n");
        if estimate_tokens(&rendered) == 0 {
            None
        } else {
            Some(rendered)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum MetricEvent {
    Inject {
        ts: u64,
        card_id: String,
        tokens: usize,
        live_slices: bool,
        cold_map: bool,
    },
    DedupSkip {
        ts: u64,
        card_id: String,
        saved_tokens: usize,
    },
    ZeroMatch {
        ts: u64,
    },
    GuardBlock {
        ts: u64,
        card_id: String,
        target: String,
    },
    StaleSuppress {
        ts: u64,
        card_id: String,
    },
    DistillRun {
        ts: u64,
        command: String,
        raw_tokens: usize,
        distilled_tokens: usize,
        saved_tokens: usize,
        exit_code: i32,
    },
    RedundantRead {
        ts: u64,
        path: String,
    },
    Recall {
        ts: u64,
        query: String,
        returned_cards: usize,
        tokens: usize,
    },
    Save {
        ts: u64,
        card_id: String,
        scope: String,
        tokens: usize,
    },
    CompactionRecover {
        ts: u64,
        tokens: usize,
    },
}

pub fn append_metric(repo_root: &Path, event: &MetricEvent) {
    let dir = repo_state_dir(repo_root);
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("metrics.jsonl");
    if let Ok(line) = serde_json::to_string(event)
        && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

pub fn read_metrics(repo_root: &Path) -> Vec<MetricEvent> {
    let path = repo_state_dir(repo_root).join("metrics.jsonl");
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|l| serde_json::from_str::<MetricEvent>(l).ok())
        .collect()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CardStats {
    pub injections: usize,
    pub tokens_injected: usize,
    pub dedup_skips: usize,
    pub guard_blocks: usize,
    pub stale_suppressions: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatsSummary {
    pub total_injections: usize,
    pub total_tokens_injected: usize,
    pub cold_map_injections: usize,
    pub dedup_skips: usize,
    pub dedup_tokens_saved: usize,
    pub zero_match_turns: usize,
    pub guard_blocks: usize,
    pub stale_suppressions: usize,
    pub distill_runs: usize,
    pub distill_raw_tokens: usize,
    pub distill_output_tokens: usize,
    pub distill_tokens_saved: usize,
    pub redundant_reads: usize,
    pub recall_calls: usize,
    pub save_calls: usize,
    pub compaction_recoveries: usize,
    pub per_card: HashMap<String, CardStats>,
}

pub fn compute_stats(repo_root: &Path) -> StatsSummary {
    let mut s = StatsSummary::default();
    for ev in read_metrics(repo_root) {
        match ev {
            MetricEvent::Inject {
                card_id,
                tokens,
                cold_map,
                ..
            } => {
                s.total_injections += 1;
                s.total_tokens_injected += tokens;
                if cold_map {
                    s.cold_map_injections += 1;
                } else {
                    let e = s.per_card.entry(card_id).or_default();
                    e.injections += 1;
                    e.tokens_injected += tokens;
                }
            }
            MetricEvent::DedupSkip {
                card_id,
                saved_tokens,
                ..
            } => {
                s.dedup_skips += 1;
                s.dedup_tokens_saved += saved_tokens;
                s.per_card.entry(card_id).or_default().dedup_skips += 1;
            }
            MetricEvent::ZeroMatch { .. } => s.zero_match_turns += 1,
            MetricEvent::GuardBlock { card_id, .. } => {
                s.guard_blocks += 1;
                s.per_card.entry(card_id).or_default().guard_blocks += 1;
            }
            MetricEvent::StaleSuppress { card_id, .. } => {
                s.stale_suppressions += 1;
                s.per_card.entry(card_id).or_default().stale_suppressions += 1;
            }
            MetricEvent::DistillRun {
                raw_tokens,
                distilled_tokens,
                saved_tokens,
                ..
            } => {
                s.distill_runs += 1;
                s.distill_raw_tokens += raw_tokens;
                s.distill_output_tokens += distilled_tokens;
                s.distill_tokens_saved += saved_tokens;
            }
            MetricEvent::RedundantRead { .. } => s.redundant_reads += 1,
            MetricEvent::Recall { .. } => s.recall_calls += 1,
            MetricEvent::Save { .. } => s.save_calls += 1,
            MetricEvent::CompactionRecover { .. } => s.compaction_recoveries += 1,
        }
    }
    s
}

/// Computes bounded local ROI multipliers (`0.75..=1.25`) per card for router scoring.
pub fn compute_roi_multipliers(repo_root: &Path, deck: &Deck) -> HashMap<String, f64> {
    let stats = compute_stats(repo_root);
    let mut out = HashMap::new();
    for id in deck.cards.keys() {
        if let Some(cs) = stats.per_card.get(id) {
            let mut mult = 1.0f64;
            if cs.guard_blocks > 0 {
                mult += 0.15;
            }
            if cs.dedup_skips >= 2 {
                // Re-triggered in the same active work area = consistently relevant
                mult += 0.08;
            }
            if cs.stale_suppressions >= 2 {
                mult -= 0.15;
            }
            out.insert(id.clone(), mult.clamp(0.75, 1.25));
        }
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateObservation {
    pub id: String,
    pub ts: u64,
    pub kind: String,
    pub summary: String,
    pub suggested_trigger: String,
    pub suggested_body: String,
}

pub fn append_candidate(repo_root: &Path, cand: &CandidateObservation) {
    let dir = repo_state_dir(repo_root);
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("candidates.jsonl");
    if let Ok(line) = serde_json::to_string(cand)
        && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

pub fn read_candidates(repo_root: &Path) -> Vec<CandidateObservation> {
    let path = repo_state_dir(repo_root).join("candidates.jsonl");
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|l| serde_json::from_str::<CandidateObservation>(l).ok())
        .collect()
}

pub fn looks_like_user_correction(prompt: &str) -> bool {
    let low = prompt.trim().to_ascii_lowercase();
    let prefixes = [
        "no,",
        "nope,",
        "don't ",
        "do not ",
        "never ",
        "stop ",
        "actually,",
        "wrong ",
        "that's wrong",
        "instead of ",
    ];
    prefixes.iter().any(|p| low.starts_with(p))
        || low.contains("don't use ")
        || low.contains("never run ")
        || low.contains("stop using ")
}

fn write_file_atomic(path: &Path, content: &str) {
    let pid = std::process::id();
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("state");
    let tmp = path.with_file_name(format!(".{name}.{pid}.tmp"));
    if fs::write(&tmp, content.as_bytes()).is_ok() && fs::rename(&tmp, path).is_err() {
        if path.exists() {
            let _ = fs::remove_file(path);
            let _ = fs::rename(&tmp, path);
        } else {
            let _ = fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_detection_resets_dedup_and_flags_working_set() {
        let mut s = SessionState {
            conversation_id: "conv-1".into(),
            ..SessionState::default()
        };
        s.injected_cards.insert("auth".into(), "abc".into());
        s.tokens_injected_session = 400;
        assert!(!s.check_compaction(12));
        assert!(!s.check_compaction(18));
        assert!(s.check_compaction(4));
        assert!(s.injected_cards.is_empty());
        assert_eq!(s.tokens_injected_session, 0);
        assert!(s.needs_working_set_reinject);
    }

    #[test]
    fn detects_redundant_reads_until_file_changes() {
        let mut s = SessionState::default();
        assert!(!s.record_read("src/main.rs", "hash1", (1, 100)));
        assert!(s.record_read("src/main.rs", "hash1", (10, 80)));
        assert!(!s.record_read("src/main.rs", "hash2", (10, 80)));
    }
}
