//! The deterministic local token estimate shared by Resource footprints and Contexts.

/// Approximates how many model tokens `text` takes: one per run of up to four word characters
/// and one per other non-space character. A local reference estimate, not provider billing.
#[must_use]
pub fn approximate_tokens(text: &str) -> u64 {
    let mut tokens = 0_u64;
    let mut word_bytes = 0_usize;
    for character in text.chars() {
        if character.is_whitespace() {
            if word_bytes > 0 {
                tokens = tokens.saturating_add(1);
                word_bytes = 0;
            }
        } else if character.is_alphanumeric() || character == '_' {
            word_bytes = word_bytes.saturating_add(character.len_utf8());
            if word_bytes >= 4 {
                tokens = tokens.saturating_add(1);
                word_bytes = 0;
            }
        } else {
            if word_bytes > 0 {
                tokens = tokens.saturating_add(1);
                word_bytes = 0;
            }
            tokens = tokens.saturating_add(1);
        }
    }
    if word_bytes > 0 {
        tokens = tokens.saturating_add(1);
    }
    tokens
}
