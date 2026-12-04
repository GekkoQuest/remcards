use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

use crate::deck::tokens::{DEFAULT_SESSION_BUDGET, DEFAULT_TURN_BUDGET};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DeckTier {
    Global,
    #[default]
    Repo,
    Local,
}

impl DeckTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Repo => "repo",
            Self::Local => "local",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CardKind {
    Subsystem,
    #[default]
    Workflow,
    Gotcha,
    Arch,
    Command,
    Pref,
}

impl CardKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Subsystem => "subsystem",
            Self::Workflow => "workflow",
            Self::Gotcha => "gotcha",
            Self::Arch => "arch",
            Self::Command => "command",
            Self::Pref => "pref",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "subsystem" | "sub" => Some(Self::Subsystem),
            "workflow" | "wf" => Some(Self::Workflow),
            "gotcha" | "trap" => Some(Self::Gotcha),
            "arch" | "architecture" => Some(Self::Arch),
            "command" | "cmd" => Some(Self::Command),
            "pref" | "preference" => Some(Self::Pref),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
}

impl Priority {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "normal" | "med" | "medium" => Some(Self::Normal),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    pub fn weight(&self) -> f64 {
        match self {
            Self::Low => 0.75,
            Self::Normal => 1.0,
            Self::High => 1.25,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CardSource {
    #[default]
    Human,
    Scan,
    Agent,
    Consolidate,
}

impl CardSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Scan => "scan",
            Self::Agent => "agent",
            Self::Consolidate => "consolidate",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "human" => Some(Self::Human),
            "scan" => Some(Self::Scan),
            "agent" => Some(Self::Agent),
            "consolidate" => Some(Self::Consolidate),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Triggers {
    pub paths: Vec<String>,
    pub cmd: Option<String>,
    pub err: Option<String>,
    pub ask: Vec<String>,
    pub always: bool,
}

impl Triggers {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
            && self.cmd.is_none()
            && self.err.is_none()
            && self.ask.is_empty()
            && !self.always
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Anchor {
    File {
        path: String,
        sha256: String,
    },
    Symbol {
        path: String,
        symbol: String,
        sha256: String,
    },
}

impl Anchor {
    pub fn path(&self) -> &str {
        match self {
            Self::File { path, .. } | Self::Symbol { path, .. } => path,
        }
    }

    pub fn sha256(&self) -> &str {
        match self {
            Self::File { sha256, .. } | Self::Symbol { sha256, .. } => sha256,
        }
    }

    pub fn format_spec(&self) -> String {
        match self {
            Self::File { path, sha256 } => format!("{path}#sha256:{sha256}"),
            Self::Symbol {
                path,
                symbol,
                sha256,
            } => format!("{path}::{symbol}#sha256:{sha256}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SliceSpec {
    pub path: String,
    pub symbols: Vec<String>,
    pub include_callers: bool,
}

impl SliceSpec {
    pub fn format_spec(&self) -> String {
        let mut out = self.path.clone();
        if !self.symbols.is_empty() {
            out.push_str(" :: ");
            out.push_str(&self.symbols.join(", "));
        }
        if self.include_callers {
            out.push_str(" +callers");
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuardAction {
    Deny,
    Warn,
    Ask,
}

impl GuardAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::Warn => "warn",
            Self::Ask => "ask",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "deny" => Some(Self::Deny),
            "warn" => Some(Self::Warn),
            "ask" => Some(Self::Ask),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GuardMatcher {
    Cmd(String),
    Paths(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GuardRule {
    pub action: GuardAction,
    pub matcher: GuardMatcher,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkflowDef {
    pub name: String,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub kind: CardKind,
    pub triggers: Triggers,
    pub anchors: Vec<Anchor>,
    pub slices: Vec<SliceSpec>,
    pub guard: Option<GuardRule>,
    pub priority: Priority,
    pub source: CardSource,
    pub updated: Option<String>,
    pub body: String,
    #[serde(default)]
    pub tier: DeckTier,
}

impl Card {
    pub fn new(id: impl Into<String>, kind: CardKind, body: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind,
            triggers: Triggers::default(),
            anchors: Vec::new(),
            slices: Vec::new(),
            guard: None,
            priority: Priority::Normal,
            source: CardSource::Human,
            updated: None,
            body: body.into().trim().to_string(),
            tier: DeckTier::Repo,
        }
    }

    /// Guardrails are trusted only when authored in committed repo or global decks.
    pub fn is_guard_trusted(&self) -> bool {
        matches!(self.tier, DeckTier::Repo | DeckTier::Global)
    }

    pub fn workflows(&self) -> Vec<WorkflowDef> {
        let mut defs = Vec::new();
        for line in self.body.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("> ")
                && let Some((name, cmd)) = rest.split_once(':')
            {
                let name = name.trim();
                let cmd = cmd.trim().trim_matches('`');
                if !name.is_empty() && !cmd.is_empty() {
                    defs.push(WorkflowDef {
                        name: name.to_string(),
                        command: cmd.to_string(),
                    });
                }
            }
        }
        defs
    }

    pub fn invariants(&self) -> Vec<&str> {
        self.body
            .lines()
            .filter_map(|line| line.trim().strip_prefix("! "))
            .collect()
    }

    pub fn anti_patterns(&self) -> Vec<&str> {
        self.body
            .lines()
            .filter_map(|line| line.trim().strip_prefix("X "))
            .collect()
    }

    pub fn content_fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.id.as_bytes());
        hasher.update(b"\n");
        hasher.update(self.body.as_bytes());
        for s in &self.slices {
            hasher.update(b"\nslice:");
            hasher.update(s.format_spec().as_bytes());
        }
        for a in &self.anchors {
            hasher.update(b"\nanchor:");
            hasher.update(a.format_spec().as_bytes());
        }
        hex_prefix(&hasher.finalize(), 12)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deck {
    pub version: u32,
    pub turn_budget: usize,
    pub session_budget: usize,
    pub cards: BTreeMap<String, Card>,
}

impl Default for Deck {
    fn default() -> Self {
        Self {
            version: 1,
            turn_budget: DEFAULT_TURN_BUDGET,
            session_budget: DEFAULT_SESSION_BUDGET,
            cards: BTreeMap::new(),
        }
    }
}

impl Deck {
    pub fn insert(&mut self, card: Card) {
        self.cards.insert(card.id.clone(), card);
    }

    pub fn find_workflow(&self, name: &str) -> Option<(&Card, WorkflowDef)> {
        let target = name.trim();
        for card in self.cards.values() {
            for wf in card.workflows() {
                if wf.name == target {
                    return Some((card, wf));
                }
            }
        }
        None
    }
}

pub fn validate_card_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 {
        return Err(format!("card id '{id}' must be 1..=64 characters long"));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(format!(
            "card id '{id}' must start with a lowercase letter or digit"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        return Err(format!("card id '{id}' may only contain [a-z0-9_-]"));
    }
    Ok(())
}

pub fn normalize_rel_path(path: &str) -> String {
    let replaced = path.trim().replace('\\', "/");
    replaced.strip_prefix("./").unwrap_or(&replaced).to_string()
}

pub fn hex_prefix(bytes: &[u8], hex_len: usize) -> String {
    let mut out = String::with_capacity(hex_len);
    for b in bytes {
        if out.len() >= hex_len {
            break;
        }
        use std::fmt::Write;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out.truncate(hex_len);
    out
}
