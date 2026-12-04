use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

use crate::deck::model::{Deck, DeckTier};
use crate::deck::parser::{ParseError, parse_deck};

pub const REPO_DECK_FILE: &str = ".remcards.deck";
pub const LOCAL_DECK_FILE: &str = ".remcards.local.deck";
pub const GLOBAL_DECK_FILE: &str = "global.deck";

#[derive(Debug, Error)]
pub enum LayerError {
    #[error("failed reading deck '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed parsing deck '{path}': {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: ParseError,
    },
}

#[derive(Debug, Clone)]
pub struct DeckPaths {
    pub repo_root: PathBuf,
    pub global_deck: PathBuf,
    pub repo_deck: PathBuf,
    pub local_deck: PathBuf,
}

impl DeckPaths {
    pub fn for_repo(repo_root: &Path) -> Self {
        let home_base = remcards_home_dir();
        Self {
            repo_root: repo_root.to_path_buf(),
            global_deck: home_base.join(GLOBAL_DECK_FILE),
            repo_deck: repo_root.join(REPO_DECK_FILE),
            local_deck: repo_root.join(LOCAL_DECK_FILE),
        }
    }

    pub fn path_for_tier(&self, tier: DeckTier) -> &Path {
        match tier {
            DeckTier::Global => &self.global_deck,
            DeckTier::Repo => &self.repo_deck,
            DeckTier::Local => &self.local_deck,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoadedDecks {
    pub paths: DeckPaths,
    pub merged: Deck,
    pub has_repo_or_local: bool,
}

pub fn remcards_home_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("REMCARDS_HOME")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".remcards")
}

/// Walks upward from `start` to find a directory containing `.git` or `.remcards.deck`.
/// Falls back to `start` itself if none is found.
pub fn find_repo_root(start: &Path) -> PathBuf {
    let raw_abs = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    let abs = strip_windows_verbatim(raw_abs);
    let mut cur = if abs.is_file() {
        abs.parent().unwrap_or(&abs).to_path_buf()
    } else {
        abs.clone()
    };

    loop {
        if cur.join(".git").exists() || cur.join(REPO_DECK_FILE).exists() {
            return cur;
        }
        if !cur.pop() {
            return abs;
        }
    }
}

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str()
            && let Some(stripped) = s.strip_prefix(r"\\?\")
        {
            return PathBuf::from(stripped);
        }
    }
    path
}

pub fn load_single_deck(path: &Path, tier: DeckTier) -> Result<Option<Deck>, LayerError> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path).map_err(|source| LayerError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let deck = parse_deck(&raw, tier).map_err(|source| LayerError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(Some(deck))
}

/// Loads and merges the 3 tiers in strict precedence: Global < Repo < Local.
pub fn load_merged_deck(start_dir: &Path) -> Result<LoadedDecks, LayerError> {
    let repo_root = find_repo_root(start_dir);
    let paths = DeckPaths::for_repo(&repo_root);
    let mut merged = Deck::default();
    let mut has_repo_or_local = false;

    for (path, tier) in [
        (&paths.global_deck, DeckTier::Global),
        (&paths.repo_deck, DeckTier::Repo),
        (&paths.local_deck, DeckTier::Local),
    ] {
        if let Some(d) = load_single_deck(path, tier)? {
            if matches!(tier, DeckTier::Repo | DeckTier::Local) {
                has_repo_or_local = true;
            }
            if tier != DeckTier::Global {
                merged.turn_budget = d.turn_budget;
                merged.session_budget = d.session_budget;
            }
            for (id, card) in d.cards {
                merged.cards.insert(id, card);
            }
        }
    }

    Ok(LoadedDecks {
        paths,
        merged,
        has_repo_or_local,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::model::{Card, CardKind};
    use crate::deck::writer::write_deck_atomic;
    use tempfile::TempDir;

    #[test]
    fn three_tier_precedence_and_guard_trust() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("myrepo");
        fs::create_dir_all(repo.join(".git")).unwrap();

        let mut repo_deck = Deck::default();
        let mut c1 = Card::new("shared", CardKind::Workflow, "! from repo");
        c1.tier = DeckTier::Repo;
        repo_deck.insert(c1);
        write_deck_atomic(&repo.join(REPO_DECK_FILE), &repo_deck).unwrap();

        let mut local_deck = Deck::default();
        let mut c2 = Card::new("shared", CardKind::Workflow, "! overridden locally");
        c2.tier = DeckTier::Local;
        local_deck.insert(c2);
        write_deck_atomic(&repo.join(LOCAL_DECK_FILE), &local_deck).unwrap();

        let paths = DeckPaths {
            repo_root: repo.clone(),
            global_deck: tmp.path().join("global.deck"),
            repo_deck: repo.join(REPO_DECK_FILE),
            local_deck: repo.join(LOCAL_DECK_FILE),
        };
        let d_repo = load_single_deck(&paths.repo_deck, DeckTier::Repo)
            .unwrap()
            .unwrap();
        let d_local = load_single_deck(&paths.local_deck, DeckTier::Local)
            .unwrap()
            .unwrap();
        assert!(d_repo.cards["shared"].is_guard_trusted());
        assert!(!d_local.cards["shared"].is_guard_trusted());
    }
}
