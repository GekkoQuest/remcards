use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use thiserror::Error;

use crate::deck::model::{Anchor, Card, hex_prefix};
use crate::hydrate::symbols::extract_symbol_source;

#[derive(Debug, Error)]
pub enum AnchorError {
    #[error("anchored file '{path}' not found")]
    MissingFile { path: String },
    #[error("anchored symbol '{symbol}' not found in '{path}'")]
    MissingSymbol { path: String, symbol: String },
    #[error("failed reading '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftDetail {
    pub anchor: Anchor,
    pub reason: String,
    pub actual_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnchorStatus {
    Fresh,
    Drifted(Vec<DriftDetail>),
}

impl AnchorStatus {
    pub fn is_fresh(&self) -> bool {
        matches!(self, Self::Fresh)
    }
}

/// Computes a normalized (LF) 12-hex-char SHA-256 prefix so Windows CRLF and Unix LF match identically.
pub fn compute_content_hash(content: &str) -> String {
    let normalized = content.replace("\r\n", "\n");
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    hex_prefix(&hasher.finalize(), 12)
}

pub fn compute_anchor(
    repo_root: &Path,
    path: &str,
    symbol: Option<&str>,
) -> Result<Anchor, AnchorError> {
    let full = repo_root.join(path);
    if !full.exists() {
        return Err(AnchorError::MissingFile {
            path: path.to_string(),
        });
    }
    let content = fs::read_to_string(&full).map_err(|source| AnchorError::Io {
        path: path.to_string(),
        source,
    })?;
    if let Some(sym) = symbol {
        let (_, _, span_src) = extract_symbol_source(&full, &content, sym).ok_or_else(|| {
            AnchorError::MissingSymbol {
                path: path.to_string(),
                symbol: sym.to_string(),
            }
        })?;
        Ok(Anchor::Symbol {
            path: path.to_string(),
            symbol: sym.to_string(),
            sha256: compute_content_hash(&span_src),
        })
    } else {
        Ok(Anchor::File {
            path: path.to_string(),
            sha256: compute_content_hash(&content),
        })
    }
}

pub fn verify_anchor(anchor: &Anchor, repo_root: &Path) -> Result<(), DriftDetail> {
    match anchor {
        Anchor::File { path, sha256 } => match compute_anchor(repo_root, path, None) {
            Ok(actual) => {
                if actual.sha256().starts_with(sha256) || sha256.starts_with(actual.sha256()) {
                    Ok(())
                } else {
                    Err(DriftDetail {
                        anchor: anchor.clone(),
                        reason: format!("file '{path}' changed"),
                        actual_hash: Some(actual.sha256().to_string()),
                    })
                }
            }
            Err(err) => Err(DriftDetail {
                anchor: anchor.clone(),
                reason: err.to_string(),
                actual_hash: None,
            }),
        },
        Anchor::Symbol {
            path,
            symbol,
            sha256,
        } => match compute_anchor(repo_root, path, Some(symbol)) {
            Ok(actual) => {
                if actual.sha256().starts_with(sha256) || sha256.starts_with(actual.sha256()) {
                    Ok(())
                } else {
                    Err(DriftDetail {
                        anchor: anchor.clone(),
                        reason: format!("symbol '{symbol}' in '{path}' changed"),
                        actual_hash: Some(actual.sha256().to_string()),
                    })
                }
            }
            Err(err) => Err(DriftDetail {
                anchor: anchor.clone(),
                reason: err.to_string(),
                actual_hash: None,
            }),
        },
    }
}

pub fn verify_card_anchors(card: &Card, repo_root: &Path) -> AnchorStatus {
    if card.anchors.is_empty() {
        return AnchorStatus::Fresh;
    }
    let mut drifted = Vec::new();
    for anchor in &card.anchors {
        if let Err(detail) = verify_anchor(anchor, repo_root) {
            drifted.push(detail);
        }
    }
    if drifted.is_empty() {
        AnchorStatus::Fresh
    } else {
        AnchorStatus::Drifted(drifted)
    }
}

/// Refreshes all existing anchors on a card from current disk state, returning warnings for missing targets.
pub fn refresh_card_anchors(card: &mut Card, repo_root: &Path) -> Vec<String> {
    let mut warnings = Vec::new();
    for anchor in &mut card.anchors {
        match anchor {
            Anchor::File { path, sha256 } => match compute_anchor(repo_root, path, None) {
                Ok(updated) => *sha256 = updated.sha256().to_string(),
                Err(err) => warnings.push(err.to_string()),
            },
            Anchor::Symbol {
                path,
                symbol,
                sha256,
            } => match compute_anchor(repo_root, path, Some(symbol)) {
                Ok(updated) => *sha256 = updated.sha256().to_string(),
                Err(err) => warnings.push(err.to_string()),
            },
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn symbol_anchor_survives_unrelated_edits_and_detects_real_edits() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("auth.rs");
        fs::write(
            &file,
            "pub fn helper() -> i32 { 1 }\n\npub fn rotate_token(x: &str) -> bool {\n    !x.is_empty()\n}\n",
        )
        .unwrap();

        let anchor = compute_anchor(tmp.path(), "auth.rs", Some("rotate_token")).unwrap();
        assert!(verify_anchor(&anchor, tmp.path()).is_ok());

        // Shift rotate_token down by adding unrelated code above -> symbol anchor MUST stay fresh!
        fs::write(
            &file,
            "pub fn helper() -> i32 { 42 }\npub fn extra() {}\n\n\npub fn rotate_token(x: &str) -> bool {\n    !x.is_empty()\n}\n",
        )
        .unwrap();
        assert!(verify_anchor(&anchor, tmp.path()).is_ok());

        // Now modify rotate_token body -> MUST drift!
        fs::write(
            &file,
            "pub fn helper() -> i32 { 42 }\n\npub fn rotate_token(x: &str) -> bool {\n    x.len() > 10\n}\n",
        )
        .unwrap();
        assert!(verify_anchor(&anchor, tmp.path()).is_err());
    }
}
