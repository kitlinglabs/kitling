//! Text relevance, in memory: a simple ranking for lists that live in memory rather than in a
//! search index (Discover's parsed catalogs, sources plan Phase 9).
//!
//! It follows the shape of the Library's Prompt search (`storage`'s `prompt_page`, SQLite FTS5
//! over a trigram index) and shares its field weights ([`FIELD_WEIGHTS`]) and its query rule
//! ([`MIN_INDEXED_CHARS`]), so a name match outranks an identifier match, which outranks a
//! description match, which outranks a content match. The two orders are alike, not identical:
//!
//! - A query is split on whitespace. Each word of at least [`MIN_INDEXED_CHARS`] characters must
//!   appear in some field as a case-insensitive substring and ranks the match; shorter words
//!   must also appear but do not rank. A document matches only when every word does.
//! - The score is the sum, over the ranking words and the fields, of the field's weight times
//!   the word's occurrences in the field.
//! - Ties, and queries with no ranking word, fall back to the name, case-insensitively, then the
//!   order given.
//! - Case is folded with [`char::to_lowercase`], the same way for the query and the fields, so
//!   `É` matches `é` and `ẞ` matches `ß`.

/// Field weights, in field order: name, identifier (a slug or owner/repository), description,
/// content. Prompt search orders by `bm25` with these weights.
pub const FIELD_WEIGHTS: [f64; 4] = [10.0, 8.0, 4.0, 1.0];

/// The shortest word a trigram index can match, and so the shortest word that ranks.
pub const MIN_INDEXED_CHARS: usize = 3;

/// One document's fields, in [`FIELD_WEIGHTS`] order.
pub type Fields<'a> = [&'a str; 4];

/// A parsed search query.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextQuery {
    /// Words that rank, folded.
    indexed: Vec<String>,
    /// Words too short to rank, folded; they still must match.
    short: Vec<String>,
}

impl TextQuery {
    /// Splits `query` into words, as Prompt search does.
    #[must_use]
    pub fn parse(query: &str) -> Self {
        let (indexed, short): (Vec<String>, Vec<String>) = query
            .split_whitespace()
            .map(fold)
            .partition(|word| word.chars().count() >= MIN_INDEXED_CHARS);
        Self { indexed, short }
    }

    /// Whether the query has no words at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.indexed.is_empty() && self.short.is_empty()
    }

    /// Whether `fields` holds every word of the query.
    fn matches(&self, fields: &[String; 4]) -> bool {
        self.indexed
            .iter()
            .chain(&self.short)
            .all(|word| fields.iter().any(|field| field.contains(word.as_str())))
    }

    /// The weighted count of the ranking words in `fields`.
    fn score(&self, fields: &[String; 4]) -> f64 {
        self.indexed
            .iter()
            .flat_map(|word| {
                fields
                    .iter()
                    .zip(FIELD_WEIGHTS)
                    .map(move |(field, weight)| {
                        #[allow(clippy::cast_precision_loss)] // Bounded catalogs.
                        let count = field.matches(word.as_str()).count() as f64;
                        weight * count
                    })
            })
            .sum()
    }
}

/// `text` in lower case, one character at a time; the query and the fields fold alike.
fn fold(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// The documents of `documents` that match `query`, best first, by index.
///
/// An empty query matches nothing; ranking needs a word.
#[must_use]
pub fn rank(query: &TextQuery, documents: &[Fields<'_>]) -> Vec<usize> {
    if query.is_empty() {
        return Vec::new();
    }
    let folded: Vec<[String; 4]> = documents.iter().map(|fields| fields.map(fold)).collect();
    let mut matched: Vec<(usize, f64)> = folded
        .iter()
        .enumerate()
        .filter(|(_, fields)| query.matches(fields))
        .map(|(index, fields)| (index, query.score(fields)))
        .collect();
    matched.sort_by(|(left, left_score), (right, right_score)| {
        right_score
            .total_cmp(left_score)
            .then_with(|| folded[*left][0].cmp(&folded[*right][0]))
            .then_with(|| left.cmp(right))
    });
    matched.into_iter().map(|(index, _)| index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranked(query: &str, documents: &[Fields<'_>]) -> Vec<usize> {
        rank(&TextQuery::parse(query), documents)
    }

    /// A name match outranks an identifier match, which outranks a description match, which
    /// outranks a content match; a document that misses a word does not match.
    #[test]
    fn fields_rank_by_weight() {
        let documents = [
            [
                "Tidy changes",
                "acme/tidy",
                "Turns release changes into notes",
                "",
            ],
            ["Changelog", "acme/release-tools", "Writes changelogs", ""],
            [
                "Release notes",
                "acme/skills",
                "Notes from merged changes",
                "",
            ],
            [
                "Summaries",
                "acme/summaries",
                "Short summaries",
                "mentions release",
            ],
            ["Unrelated", "acme/other", "Nothing here", ""],
        ];
        assert_eq!(ranked("release", &documents), vec![2, 1, 0, 3]);
        assert_eq!(ranked("release notes", &documents), vec![2, 0]);
        assert_eq!(
            ranked("RELEASE", &documents),
            vec![2, 1, 0, 3],
            "case-folded"
        );
        assert_eq!(ranked("lease", &documents), vec![2, 1, 0, 3], "substrings");
        assert_eq!(ranked("absent", &documents), [] as [usize; 0]);
        assert_eq!(ranked("   ", &documents), [] as [usize; 0]);
    }

    /// One field's weight decides against the next field's, whatever the order given: each
    /// document holds the word once, in one field.
    #[test]
    fn the_field_order_is_name_identifier_description_content() {
        let documents = [
            ["Other", "x/other", "", "notes"],
            ["Other", "x/other", "notes", ""],
            ["Other", "x/notes", "", ""],
            ["Notes", "x/other", "", ""],
        ];
        assert_eq!(ranked("notes", &documents), vec![3, 2, 1, 0]);
    }

    /// A word that fills the name twice outranks one that appears once, and a short word filters
    /// without ranking (ties fall back to the name).
    #[test]
    fn frequency_and_short_words() {
        let documents = [
            ["Zeta sql", "x/zeta", "", ""],
            ["Alpha sql sql", "x/alpha", "", ""],
            ["Beta", "x/beta", "an ai helper", ""],
            ["Gamma ai", "x/gamma", "", ""],
        ];
        assert_eq!(ranked("sql", &documents), vec![1, 0]);
        assert_eq!(ranked("ai", &documents), vec![2, 3], "by name: beta, gamma");
        assert_eq!(ranked("ai gamma", &documents), vec![3]);
    }

    /// Case folds beyond ASCII, the same way on both sides: accented capitals, the capital sharp
    /// s, and ties ordered by the folded name.
    #[test]
    fn non_ascii_text_folds_alike_on_both_sides() {
        let documents = [
            ["Écrire des notes", "x/ecrire", "", ""],
            ["Straße", "x/strasse", "", ""],
            ["ÉTÉ", "x/ete", "écrire", ""],
            ["été", "x/summer", "écrire", ""],
        ];
        assert_eq!(ranked("ÉCRIRE", &documents), vec![0, 2, 3]);
        assert_eq!(ranked("écrire", &documents), vec![0, 2, 3]);
        assert_eq!(ranked("straße", &documents), vec![1]);
        assert_eq!(ranked("STRAẞE", &documents), vec![1], "ẞ folds to ß");
        assert_eq!(
            ranked("été", &documents),
            vec![2, 3],
            "a tie, by folded name"
        );
    }
}
