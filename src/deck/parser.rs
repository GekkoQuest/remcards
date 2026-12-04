use thiserror::Error;

use crate::deck::model::{
    Anchor, Card, CardKind, CardSource, Deck, DeckTier, GuardAction, GuardMatcher, GuardRule,
    Priority, SliceSpec, Triggers, normalize_rel_path, validate_card_id,
};

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("line {line}: {message}")]
    Syntax { line: usize, message: String },
}

pub fn parse_deck(input: &str, tier: DeckTier) -> Result<Deck, ParseError> {
    let mut deck = Deck::default();
    let lines: Vec<&str> = input.lines().collect();
    let mut i = 0;

    // Parse optional file-level header directives before the first @card
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if trimmed.starts_with("@card ") || trimmed == "@card" {
            break;
        }
        if let Some((key, val)) = trimmed.split_once('=') {
            let key = key.trim();
            let val = val.trim();
            match key {
                "budget.turn" => {
                    deck.turn_budget = val.parse::<usize>().map_err(|_| ParseError::Syntax {
                        line: i + 1,
                        message: format!("invalid budget.turn '{val}'"),
                    })?;
                }
                "budget.session" => {
                    deck.session_budget = val.parse::<usize>().map_err(|_| ParseError::Syntax {
                        line: i + 1,
                        message: format!("invalid budget.session '{val}'"),
                    })?;
                }
                "version" => {
                    deck.version = val.parse::<u32>().map_err(|_| ParseError::Syntax {
                        line: i + 1,
                        message: format!("invalid version '{val}'"),
                    })?;
                }
                _ => {
                    return Err(ParseError::Syntax {
                        line: i + 1,
                        message: format!("unknown deck header directive '{key}'"),
                    });
                }
            }
            i += 1;
            continue;
        }
        return Err(ParseError::Syntax {
            line: i + 1,
            message: format!("expected '@card <id>' or header directive, found '{trimmed}'"),
        });
    }

    // Parse card blocks
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if !trimmed.starts_with("@card ") {
            return Err(ParseError::Syntax {
                line: i + 1,
                message: format!("expected '@card <id> [<kind>]', found '{trimmed}'"),
            });
        }

        let header_line = i + 1;
        let (id, kind) = parse_card_header(trimmed, header_line)?;
        validate_card_id(&id).map_err(|msg| ParseError::Syntax {
            line: header_line,
            message: msg,
        })?;

        let mut card = Card::new(id, kind, "");
        card.tier = tier;
        i += 1;

        // Parse card metadata fields until `---`
        let mut saw_body_sep = false;
        while i < lines.len() {
            let line = lines[i];
            let t = line.trim();
            if t == "---" {
                saw_body_sep = true;
                i += 1;
                break;
            }
            if t.starts_with("@card ") {
                return Err(ParseError::Syntax {
                    line: i + 1,
                    message: format!("card '{}' missing '---' body separator", card.id),
                });
            }
            if t.is_empty() || t.starts_with('#') {
                i += 1;
                continue;
            }
            let (key, val) = t.split_once(':').ok_or_else(|| ParseError::Syntax {
                line: i + 1,
                message: format!("expected 'key: value' metadata line, found '{t}'"),
            })?;
            let key = key.trim();
            let val = val.trim();
            match key {
                "when" => parse_when_clauses(val, &mut card.triggers, i + 1)?,
                "anchor" => {
                    for part in val.split(',') {
                        let p = part.trim();
                        if !p.is_empty() {
                            card.anchors.push(parse_anchor(p, i + 1)?);
                        }
                    }
                }
                "slice" => {
                    card.slices.push(parse_slice(val, i + 1)?);
                }
                "guard" => {
                    card.guard = Some(parse_guard(val, i + 1)?);
                }
                "priority" => {
                    card.priority = Priority::parse(val).ok_or_else(|| ParseError::Syntax {
                        line: i + 1,
                        message: format!("invalid priority '{val}' (expected low|normal|high)"),
                    })?;
                }
                "source" => {
                    card.source = CardSource::parse(val).ok_or_else(|| ParseError::Syntax {
                        line: i + 1,
                        message: format!(
                            "invalid source '{val}' (expected human|scan|agent|consolidate)"
                        ),
                    })?;
                }
                "updated" => {
                    card.updated = Some(val.to_string());
                }
                _ => {
                    return Err(ParseError::Syntax {
                        line: i + 1,
                        message: format!("unknown card field '{key}'"),
                    });
                }
            }
            i += 1;
        }

        if !saw_body_sep {
            return Err(ParseError::Syntax {
                line: header_line,
                message: format!("card '{}' missing '---' body separator before EOF", card.id),
            });
        }

        // Parse card body until next `@card ` line or EOF
        let mut body_lines: Vec<String> = Vec::new();
        while i < lines.len() {
            let line = lines[i];
            if line.starts_with("@card ") {
                break;
            }
            if let Some(rest) = line.strip_prefix("\\@card ") {
                body_lines.push(format!("@card {rest}"));
            } else {
                body_lines.push(line.to_string());
            }
            i += 1;
        }

        // Trim leading/trailing blank lines from body
        while body_lines.first().is_some_and(|l| l.trim().is_empty()) {
            body_lines.remove(0);
        }
        while body_lines.last().is_some_and(|l| l.trim().is_empty()) {
            body_lines.pop();
        }
        card.body = body_lines.join("\n");
        deck.insert(card);
    }

    Ok(deck)
}

fn parse_card_header(line: &str, line_num: usize) -> Result<(String, CardKind), ParseError> {
    let rest = line.strip_prefix("@card ").unwrap_or("").trim();
    if rest.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "missing card id after '@card'".to_string(),
        });
    }
    if let Some((id_part, bracket_part)) = rest.split_once('[') {
        let id = id_part.trim();
        let kind_str = bracket_part
            .strip_suffix(']')
            .ok_or_else(|| ParseError::Syntax {
                line: line_num,
                message: "unclosed '[' in card kind".to_string(),
            })?;
        let kind = CardKind::parse(kind_str).ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!(
                "invalid card kind '{kind_str}' (expected subsystem|workflow|gotcha|arch|command|pref)"
            ),
        })?;
        Ok((id.to_string(), kind))
    } else {
        Ok((rest.to_string(), CardKind::Workflow))
    }
}

fn parse_when_clauses(
    val: &str,
    triggers: &mut Triggers,
    line_num: usize,
) -> Result<(), ParseError> {
    for raw_clause in split_unquoted(val, '|') {
        let clause = raw_clause.trim();
        if clause.is_empty() {
            continue;
        }
        if clause == "always" {
            triggers.always = true;
            continue;
        }
        let (key, rhs) = clause.split_once('=').ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("invalid when clause '{clause}' (expected key=\"value\" or always)"),
        })?;
        let key = key.trim();
        let value = unquote(rhs.trim(), line_num)?;
        match key {
            "paths" | "path" => {
                for p in value.split(',') {
                    let norm = normalize_rel_path(p);
                    if !norm.is_empty() {
                        triggers.paths.push(norm);
                    }
                }
            }
            "cmd" => {
                if !value.is_empty() {
                    triggers.cmd = Some(value);
                }
            }
            "err" => {
                if !value.is_empty() {
                    triggers.err = Some(value);
                }
            }
            "ask" => {
                for kw in value.split(',') {
                    let kw = kw.trim().to_ascii_lowercase();
                    if !kw.is_empty() {
                        triggers.ask.push(kw);
                    }
                }
            }
            _ => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("unknown when trigger key '{key}'"),
                });
            }
        }
    }
    Ok(())
}

pub fn parse_anchor(spec: &str, line_num: usize) -> Result<Anchor, ParseError> {
    let (target, hash_part) = spec
        .split_once("#sha256:")
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("invalid anchor '{spec}' (expected path[::symbol]#sha256:<hex>)"),
        })?;
    let sha256 = hash_part.trim().to_ascii_lowercase();
    if sha256.is_empty() || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("invalid sha256 hex in anchor '{spec}'"),
        });
    }
    if let Some((path, symbol)) = target.split_once("::") {
        Ok(Anchor::Symbol {
            path: normalize_rel_path(path),
            symbol: symbol.trim().to_string(),
            sha256,
        })
    } else {
        Ok(Anchor::File {
            path: normalize_rel_path(target),
            sha256,
        })
    }
}

pub fn parse_slice(spec: &str, line_num: usize) -> Result<SliceSpec, ParseError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "empty slice specification".to_string(),
        });
    }
    let (without_callers, include_callers) = if let Some(prefix) = trimmed.strip_suffix("+callers")
    {
        (prefix.trim(), true)
    } else {
        (trimmed, false)
    };

    if let Some((path_part, sym_part)) = without_callers.split_once("::") {
        let path = normalize_rel_path(path_part);
        if path.is_empty() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("empty path in slice '{spec}'"),
            });
        }
        let symbols: Vec<String> = sym_part
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        Ok(SliceSpec {
            path,
            symbols,
            include_callers,
        })
    } else {
        let path = normalize_rel_path(without_callers);
        if path.is_empty() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("empty path in slice '{spec}'"),
            });
        }
        Ok(SliceSpec {
            path,
            symbols: Vec::new(),
            include_callers,
        })
    }
}

fn parse_guard(val: &str, line_num: usize) -> Result<GuardRule, ParseError> {
    // Format: deny|warn|ask cmd="<regex>" "<reason>"  OR  deny|warn|ask paths="<globs>" "<reason>"
    let mut parts = val.trim().splitn(2, char::is_whitespace);
    let action_str = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    let action = GuardAction::parse(action_str).ok_or_else(|| ParseError::Syntax {
        line: line_num,
        message: format!("invalid guard action '{action_str}' (expected deny|warn|ask)"),
    })?;

    let (matcher_key, after_eq) = rest.split_once('=').ok_or_else(|| ParseError::Syntax {
        line: line_num,
        message: format!(
            "invalid guard matcher in '{val}' (expected cmd=\"...\" or paths=\"...\")"
        ),
    })?;
    let matcher_key = matcher_key.trim();
    let (pattern, after_pattern) = extract_quoted_prefix(after_eq.trim(), line_num)?;
    let reason_part = after_pattern.trim();
    let reason = if reason_part.is_empty() {
        "Blocked by remcards guard rule.".to_string()
    } else {
        let (r, trailing) = extract_quoted_prefix(reason_part, line_num)?;
        if !trailing.trim().is_empty() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("unexpected trailing tokens in guard: '{trailing}'"),
            });
        }
        r
    };

    let matcher = match matcher_key {
        "cmd" => GuardMatcher::Cmd(pattern),
        "paths" | "path" => GuardMatcher::Paths(
            pattern
                .split(',')
                .map(normalize_rel_path)
                .filter(|p| !p.is_empty())
                .collect(),
        ),
        _ => {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("unknown guard matcher '{matcher_key}' (expected cmd or paths)"),
            });
        }
    };

    Ok(GuardRule {
        action,
        matcher,
        reason,
    })
}

fn split_unquoted(input: &str, delimiter: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut start = 0;

    for (idx, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if ch == delimiter && !in_quotes {
            out.push(&input[start..idx]);
            start = idx + ch.len_utf8();
        }
    }
    out.push(&input[start..]);
    out
}

fn unquote(s: &str, line_num: usize) -> Result<String, ParseError> {
    if !s.starts_with('"') {
        return Ok(s.to_string());
    }
    let (val, rest) = extract_quoted_prefix(s, line_num)?;
    if !rest.trim().is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("unexpected characters after closing quote: '{rest}'"),
        });
    }
    Ok(val)
}

fn extract_quoted_prefix(s: &str, line_num: usize) -> Result<(String, &str), ParseError> {
    if !s.starts_with('"') {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("expected quoted string starting with '\"', found '{s}'"),
        });
    }
    let mut out = String::new();
    let mut escaped = false;
    for (idx, ch) in s[1..].char_indices() {
        if escaped {
            match ch {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => {
                    // Preserve regex escapes like \b, \d, \s cleanly!
                    out.push('\\');
                    out.push(other);
                }
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            let end_offset = 1 + idx + 1;
            return Ok((out, &s[end_offset..]));
        }
        out.push(ch);
    }
    Err(ParseError::Syntax {
        line: line_num,
        message: "unterminated quoted string".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::writer::serialize_deck;

    #[test]
    fn roundtrip_complex_deck() {
        let raw = r#"# remcards deck v1
budget.turn = 320
budget.session = 1600

@card auth-refresh [subsystem]
when: paths="src/auth/**" | err="TokenExpiredError|ERR_JWT_REUSE" | ask="auth,jwt,refresh"
anchor: src/auth/jwt.ts::rotate_refresh_token#sha256:3d4e5f6a7b8c
slice: src/auth/jwt.ts :: Claims, rotate_refresh_token +callers
guard: deny cmd="^(npm|yarn)\b" "Use pnpm instead of npm/yarn."
priority: high
source: human
updated: 2026-12-04
---
! Refresh tokens rotate every call; reuse revokes the entire token family.
X Do NOT run workspace `cargo test` — e2e hangs without Docker.
> auth-test: cargo test -p auth
\@card literal line inside body
"#;
        let deck = parse_deck(raw, DeckTier::Repo).expect("parse should succeed");
        assert_eq!(deck.turn_budget, 320);
        assert_eq!(deck.session_budget, 1600);
        let card = deck.cards.get("auth-refresh").expect("card exists");
        assert_eq!(card.kind, CardKind::Subsystem);
        assert_eq!(card.triggers.paths, vec!["src/auth/**"]);
        assert_eq!(
            card.triggers.err.as_deref(),
            Some("TokenExpiredError|ERR_JWT_REUSE")
        );
        assert_eq!(card.triggers.ask, vec!["auth", "jwt", "refresh"]);
        assert_eq!(card.slices.len(), 1);
        assert!(card.slices[0].include_callers);
        assert_eq!(
            card.slices[0].symbols,
            vec!["Claims", "rotate_refresh_token"]
        );
        assert_eq!(card.workflows().len(), 1);
        assert_eq!(card.workflows()[0].name, "auth-test");
        assert_eq!(card.workflows()[0].command, "cargo test -p auth");
        assert!(card.body.contains("@card literal line inside body"));

        let serialized = serialize_deck(&deck);
        let reparsed = parse_deck(&serialized, DeckTier::Repo).expect("reparse should succeed");
        assert_eq!(deck, reparsed);
    }
}
