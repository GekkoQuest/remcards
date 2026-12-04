pub mod layer;
pub mod model;
pub mod parser;
pub mod tokens;
pub mod writer;

pub use layer::{DeckPaths, LoadedDecks, find_repo_root, load_merged_deck};
pub use model::{
    Anchor, Card, CardKind, CardSource, Deck, DeckTier, GuardAction, GuardMatcher, GuardRule,
    Priority, SliceSpec, Triggers, WorkflowDef, normalize_rel_path, validate_card_id,
};
pub use parser::{ParseError, parse_deck};
pub use tokens::{
    ALWAYS_SESSION_START_CAP, CARD_HARD_MAX_TOKENS, CARD_SOFT_WARN_TOKENS, DEFAULT_SESSION_BUDGET,
    DEFAULT_TURN_BUDGET, TokenBudgetError, estimate_tokens, validate_card_body_budget,
};
pub use writer::{serialize_deck, write_deck_atomic};
