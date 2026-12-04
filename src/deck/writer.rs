use std::fs;
use std::io;
use std::path::Path;

use crate::deck::model::{Card, CardSource, Deck, GuardMatcher, Priority};
use crate::deck::tokens::{DEFAULT_SESSION_BUDGET, DEFAULT_TURN_BUDGET};

pub fn serialize_deck(deck: &Deck) -> String {
    let mut out = String::new();
    out.push_str("# remcards deck v1\n");
    if deck.turn_budget != DEFAULT_TURN_BUDGET {
        out.push_str(&format!("budget.turn = {}\n", deck.turn_budget));
    }
    if deck.session_budget != DEFAULT_SESSION_BUDGET {
        out.push_str(&format!("budget.session = {}\n", deck.session_budget));
    }

    for card in deck.cards.values() {
        out.push('\n');
        serialize_card(card, &mut out);
    }

    out
}

fn serialize_card(card: &Card, out: &mut String) {
    out.push_str(&format!("@card {} [{}]\n", card.id, card.kind.as_str()));

    // when: clauses
    let mut clauses = Vec::new();
    if card.triggers.always {
        clauses.push("always".to_string());
    }
    if !card.triggers.paths.is_empty() {
        clauses.push(format!(
            "paths=\"{}\"",
            escape_quotes(&card.triggers.paths.join(","))
        ));
    }
    if let Some(cmd) = &card.triggers.cmd {
        clauses.push(format!("cmd=\"{}\"", escape_quotes(cmd)));
    }
    if let Some(err) = &card.triggers.err {
        clauses.push(format!("err=\"{}\"", escape_quotes(err)));
    }
    if !card.triggers.ask.is_empty() {
        clauses.push(format!(
            "ask=\"{}\"",
            escape_quotes(&card.triggers.ask.join(","))
        ));
    }
    if !clauses.is_empty() {
        out.push_str(&format!("when: {}\n", clauses.join(" | ")));
    }

    if !card.anchors.is_empty() {
        let specs: Vec<String> = card.anchors.iter().map(|a| a.format_spec()).collect();
        out.push_str(&format!("anchor: {}\n", specs.join(", ")));
    }

    for slice in &card.slices {
        out.push_str(&format!("slice: {}\n", slice.format_spec()));
    }

    if let Some(guard) = &card.guard {
        let matcher_str = match &guard.matcher {
            GuardMatcher::Cmd(re) => format!("cmd=\"{}\"", escape_quotes(re)),
            GuardMatcher::Paths(paths) => format!("paths=\"{}\"", escape_quotes(&paths.join(","))),
        };
        out.push_str(&format!(
            "guard: {} {} \"{}\"\n",
            guard.action.as_str(),
            matcher_str,
            escape_quotes(&guard.reason)
        ));
    }

    if card.priority != Priority::Normal {
        out.push_str(&format!("priority: {}\n", card.priority.as_str()));
    }
    if card.source != CardSource::Human {
        out.push_str(&format!("source: {}\n", card.source.as_str()));
    }
    if let Some(updated) = &card.updated {
        out.push_str(&format!("updated: {updated}\n"));
    }

    out.push_str("---\n");
    for line in card.body.lines() {
        if line.starts_with("@card ") {
            out.push('\\');
        }
        out.push_str(line);
        out.push('\n');
    }
}

fn escape_quotes(s: &str) -> String {
    s.replace('"', "\\\"")
}

pub fn write_deck_atomic(path: &Path, deck: &Deck) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let content = serialize_deck(deck);
    let pid = std::process::id();
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("deck");
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.tmp"));
    fs::write(&tmp_path, content.as_bytes())?;
    // On Windows, fs::rename fails if target exists; remove-then-rename fallback handles it safely.
    if let Err(err) = fs::rename(&tmp_path, path) {
        if path.exists() {
            let _ = fs::remove_file(path);
            fs::rename(&tmp_path, path)?;
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    }
    Ok(())
}
