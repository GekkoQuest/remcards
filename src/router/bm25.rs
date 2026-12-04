use std::collections::{HashMap, HashSet};

use crate::deck::Card;
use crate::hydrate::cold_map::split_ident_tokens;

const K1: f64 = 1.2;
const B: f64 = 0.75;
const DELTA: f64 = 0.5;

struct DocStats {
    dl: f64,
    tf: HashMap<String, f64>,
    high_signal: HashSet<String>,
}

/// Lightweight BM25+ lexical scorer over a deck's cards with field weighting:
/// `ask` aliases (3.0x), card `id` tokens (2.0x), and `body` tokens (1.0x).
pub struct Bm25Index {
    doc_count: usize,
    avg_dl: f64,
    df: HashMap<String, usize>,
    docs: HashMap<String, DocStats>,
}

impl Bm25Index {
    pub fn build<'a>(cards: impl IntoIterator<Item = &'a Card>) -> Self {
        let mut docs: HashMap<String, DocStats> = HashMap::new();
        let mut df: HashMap<String, usize> = HashMap::new();
        let mut total_dl = 0.0;

        for card in cards {
            let mut tf: HashMap<String, f64> = HashMap::new();
            let mut high_signal: HashSet<String> = HashSet::new();

            for kw in &card.triggers.ask {
                for tok in tokenize(kw) {
                    *tf.entry(tok.clone()).or_insert(0.0) += 3.0;
                    high_signal.insert(tok);
                }
            }
            for tok in tokenize(&card.id) {
                *tf.entry(tok.clone()).or_insert(0.0) += 2.0;
                high_signal.insert(tok);
            }
            for p in &card.triggers.paths {
                for tok in tokenize(p) {
                    *tf.entry(tok.clone()).or_insert(0.0) += 1.5;
                    high_signal.insert(tok);
                }
            }
            for tok in tokenize(&card.body) {
                *tf.entry(tok).or_insert(0.0) += 1.0;
            }

            let dl: f64 = tf.values().sum();
            total_dl += dl;

            for term in tf.keys() {
                *df.entry(term.clone()).or_insert(0) += 1;
            }
            docs.insert(
                card.id.clone(),
                DocStats {
                    dl,
                    tf,
                    high_signal,
                },
            );
        }

        let doc_count = docs.len();
        let avg_dl = if doc_count == 0 {
            1.0
        } else {
            (total_dl / doc_count as f64).max(1.0)
        };

        Self {
            doc_count,
            avg_dl,
            df,
            docs,
        }
    }

    /// Computes normalized BM25+ score scaled into `[0.0, 7.0]`.
    pub fn score(&self, card_id: &str, query: &str) -> f64 {
        let query_terms = tokenize_unique(query);
        if query_terms.is_empty() || self.doc_count == 0 {
            return 0.0;
        }
        let Some(DocStats {
            dl,
            tf: tf_map,
            high_signal,
        }) = self.docs.get(card_id)
        else {
            return 0.0;
        };

        let n = self.doc_count as f64;
        let mut raw = 0.0;
        let mut matched_terms = 0usize;
        let mut hit_high_signal = false;

        for term in &query_terms {
            // Exact or prefix match for inflections
            let tf = if let Some(&v) = tf_map.get(term) {
                if high_signal.contains(term) {
                    hit_high_signal = true;
                }
                v
            } else if term.len() >= 5 {
                let mut best = 0.0f64;
                for (k, &v) in tf_map {
                    let len_diff = k.len().abs_diff(term.len());
                    if len_diff <= 3
                        && (k.starts_with(term.as_str())
                            || (term.starts_with(k.as_str()) && k.len() >= 5))
                    {
                        let cand = v * 0.65;
                        if cand > best {
                            best = cand;
                            if high_signal.contains(k) {
                                hit_high_signal = true;
                            }
                        }
                    }
                }
                best
            } else {
                0.0
            };
            if tf <= 0.0 {
                continue;
            }
            matched_terms += 1;
            let df = self.df.get(term).copied().unwrap_or(1) as f64;
            let idf = ((n + 1.0) / (df + 0.5)).ln().max(0.4);
            let denom = tf + K1 * (1.0 - B + B * (*dl / self.avg_dl));
            raw += idf * (((tf * (K1 + 1.0)) / denom) + DELTA);
        }

        if matched_terms == 0 {
            return 0.0;
        }

        // Damp body-only matches (0 hits on ask/id/paths) so incidental mentions
        // (e.g., "never log Stripe webhook secrets" in a logging card) don't hijack other subsystems
        if !hit_high_signal {
            raw *= if matched_terms == 1 { 0.35 } else { 0.50 };
        }

        // Smooth saturating normalization into 0..=7.0
        let coverage = matched_terms as f64 / (query_terms.len().min(6) as f64);
        let scaled = raw * (0.65 + 0.35 * coverage);
        (7.0 * (1.0 - (-scaled / 4.2).exp())).clamp(0.0, 7.0)
    }
}

pub fn tokenize(input: &str) -> Vec<String> {
    split_ident_tokens(input)
        .into_iter()
        .filter(|t| t.len() >= 2 && !is_stopword(t))
        .map(|t| light_stem(&t))
        .collect()
}

pub fn tokenize_unique(input: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tok in tokenize(input) {
        if seen.insert(tok.clone()) {
            out.push(tok);
        }
    }
    out
}

fn light_stem(word: &str) -> String {
    if word.len() <= 4 {
        return word.to_string();
    }
    if let Some(stem) = word.strip_suffix("ing")
        && stem.len() >= 3
    {
        return stem.to_string();
    }
    if let Some(stem) = word.strip_suffix("ies")
        && stem.len() >= 3
    {
        return format!("{stem}y");
    }
    if let Some(stem) = word.strip_suffix("es")
        && stem.len() >= 4
    {
        return stem.to_string();
    }
    if let Some(stem) = word.strip_suffix('s')
        && !word.ends_with("ss")
        && stem.len() >= 3
    {
        return stem.to_string();
    }
    word.to_string()
}

fn is_stopword(w: &str) -> bool {
    matches!(
        w,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "of"
            | "to"
            | "in"
            | "on"
            | "at"
            | "by"
            | "for"
            | "with"
            | "from"
            | "as"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "been"
            | "being"
            | "it"
            | "its"
            | "this"
            | "that"
            | "these"
            | "those"
            | "do"
            | "does"
            | "did"
            | "we"
            | "you"
            | "me"
            | "my"
            | "our"
            | "your"
            | "can"
            | "could"
            | "should"
            | "would"
            | "will"
            | "just"
            | "please"
            | "how"
            | "what"
            | "where"
            | "when"
            | "why"
            | "who"
            | "not"
            | "no"
            | "yes"
            | "if"
            | "else"
            | "then"
            | "than"
            | "about"
            | "into"
            | "so"
            | "all"
            | "any"
            | "some"
            | "there"
            | "here"
            | "have"
            | "has"
            | "had"
            | "check"
            | "time"
            | "wait"
            | "thanks"
            | "looks"
            | "good"
            | "summarize"
            | "progress"
            | "explain"
            | "difference"
            | "between"
            | "anything"
            | "changed"
            | "ready"
            | "far"
            | "double"
            | "zone"
            | "work"
            | "working"
            | "works"
            | "make"
            | "fix"
            | "add"
            | "run"
            | "use"
            | "using"
            | "used"
            | "file"
            | "code"
            | "issue"
            | "bug"
            | "help"
    )
}
