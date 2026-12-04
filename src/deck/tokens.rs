use thiserror::Error;

pub const CARD_SOFT_WARN_TOKENS: usize = 120;
pub const CARD_HARD_MAX_TOKENS: usize = 200;
pub const DEFAULT_TURN_BUDGET: usize = 300;
pub const DEFAULT_SESSION_BUDGET: usize = 1500;
pub const ALWAYS_SESSION_START_CAP: usize = 80;
pub const COLD_MAP_BUDGET: usize = 140;

#[derive(Debug, Error)]
pub enum TokenBudgetError {
    #[error(
        "card '{id}' body is {tokens} tokens, exceeding hard cap of {max} tokens — compress into terse ! / X / > lines"
    )]
    CardTooLarge {
        id: String,
        tokens: usize,
        max: usize,
    },
}

/// Fast BPE-calibrated deterministic token estimator (zero lookup tables).
/// Accurately approximates cl100k/o200k token counts across both English prose and source code.
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }

    let mut tokens = 0usize;
    let mut word_len = 0usize;
    let mut punct_run = 0usize;
    let mut space_run = 0usize;

    let flush_word = |len: &mut usize, tok: &mut usize| {
        if *len > 0 {
            // Average English/identifier BPE subword ~4.2 chars; short words = 1 token
            *tok += (*len).div_ceil(4);
            *len = 0;
        }
    };
    let flush_punct = |len: &mut usize, tok: &mut usize| {
        if *len > 0 {
            // Code punctuation/operators tokenize densely (~1 token per 2 chars, min 1)
            *tok += (*len).div_ceil(2);
            *len = 0;
        }
    };
    let flush_space = |len: &mut usize, tok: &mut usize| {
        if *len > 1 {
            // Single spaces merge into adjacent tokens; indentation runs take extra tokens
            *tok += (*len - 1).div_ceil(4);
        }
        *len = 0;
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            flush_punct(&mut punct_run, &mut tokens);
            flush_space(&mut space_run, &mut tokens);
            word_len += 1;
        } else if ch == '\n' {
            flush_word(&mut word_len, &mut tokens);
            flush_punct(&mut punct_run, &mut tokens);
            flush_space(&mut space_run, &mut tokens);
            tokens += 1;
        } else if ch.is_whitespace() {
            flush_word(&mut word_len, &mut tokens);
            flush_punct(&mut punct_run, &mut tokens);
            space_run += 1;
        } else if ch.is_ascii_punctuation() {
            flush_word(&mut word_len, &mut tokens);
            flush_space(&mut space_run, &mut tokens);
            punct_run += 1;
        } else {
            // Non-ASCII UTF-8 characters typically take 1-2 BPE tokens
            flush_word(&mut word_len, &mut tokens);
            flush_punct(&mut punct_run, &mut tokens);
            flush_space(&mut space_run, &mut tokens);
            tokens += 2;
        }
    }

    flush_word(&mut word_len, &mut tokens);
    flush_punct(&mut punct_run, &mut tokens);
    flush_space(&mut space_run, &mut tokens);

    tokens.max(1)
}

pub fn validate_card_body_budget(id: &str, body: &str) -> Result<(usize, bool), TokenBudgetError> {
    let tokens = estimate_tokens(body);
    if tokens > CARD_HARD_MAX_TOKENS {
        return Err(TokenBudgetError::CardTooLarge {
            id: id.to_string(),
            tokens,
            max: CARD_HARD_MAX_TOKENS,
        });
    }
    Ok((tokens, tokens > CARD_SOFT_WARN_TOKENS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimator_behaves_sanely_on_prose_and_code() {
        assert_eq!(estimate_tokens(""), 0);
        let prose = "Refresh tokens rotate on every call; reusing a prior token revokes the entire token family.";
        let t = estimate_tokens(prose);
        assert!((15..=30).contains(&t), "unexpected prose estimate: {t}");

        let code = "L73-112 fn rotate_refresh_token(tok: &str, store: &Store) -> Result<TokenPair>";
        let c = estimate_tokens(code);
        assert!((20..=45).contains(&c), "unexpected code estimate: {c}");
    }

    #[test]
    fn budget_validator_enforces_hard_cap() {
        let huge = "word ".repeat(300);
        assert!(validate_card_body_budget("big", &huge).is_err());
    }
}
