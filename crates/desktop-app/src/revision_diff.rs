//! Compares the files of two Resource revisions for the inspector's version history.
//!
//! Text files get a line-level unified diff from a longest-common-subsequence table after the
//! shared prefix and suffix are trimmed. Inputs whose remaining table would be too large fall back
//! to replacing every differing line, which keeps the panel responsive for large bundles.

use engine::read_models::{RevisionFile, RevisionFileContent};

/// Lines of unchanged context kept around each change.
const CONTEXT_LINES: usize = 3;
/// The largest LCS table built for one file; beyond it every differing line is replaced.
const MAX_TABLE_CELLS: usize = 4_000_000;

/// One line of a unified text diff.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiffLine {
    /// Present in both versions.
    Context(String),
    /// Only in the earlier (selected) version.
    Removed(String),
    /// Only in the current version.
    Added(String),
    /// Unchanged lines left out between hunks.
    Skipped(usize),
}

/// How one file differs between the selected revision and the current head.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileChange {
    /// Same bytes in both versions.
    Unchanged,
    /// Only in the current version.
    Added,
    /// Only in the selected version.
    Removed,
    /// Text in both versions with different bytes.
    TextChanged(Vec<DiffLine>),
    /// Different bytes where at least one side is not text.
    BinaryChanged,
}

/// One file of the comparison.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileDiff {
    pub relative_path: String,
    pub change: FileChange,
}

/// Compares `selected` (an earlier revision) against `current` (the head), file by file, in the
/// selected revision's order followed by files only the head has.
#[must_use]
pub fn diff_revision_files(selected: &[RevisionFile], current: &[RevisionFile]) -> Vec<FileDiff> {
    let mut diffs = selected
        .iter()
        .map(|old| {
            let change = current
                .iter()
                .find(|new| new.relative_path == old.relative_path)
                .map_or(FileChange::Removed, |new| file_change(old, new));
            FileDiff {
                relative_path: old.relative_path.clone(),
                change,
            }
        })
        .collect::<Vec<_>>();
    diffs.extend(
        current
            .iter()
            .filter(|new| {
                !selected
                    .iter()
                    .any(|old| old.relative_path == new.relative_path)
            })
            .map(|new| FileDiff {
                relative_path: new.relative_path.clone(),
                change: FileChange::Added,
            }),
    );
    diffs
}

fn file_change(old: &RevisionFile, new: &RevisionFile) -> FileChange {
    if old.digest == new.digest {
        return FileChange::Unchanged;
    }
    match (&old.content, &new.content) {
        (RevisionFileContent::Text(old), RevisionFileContent::Text(new)) => {
            FileChange::TextChanged(unified_line_diff(old, new))
        }
        _ => FileChange::BinaryChanged,
    }
}

/// A unified line diff from `old` to `new` with [`CONTEXT_LINES`] of context around changes.
#[must_use]
pub fn unified_line_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let old = old.lines().collect::<Vec<_>>();
    let new = new.lines().collect::<Vec<_>>();
    collapse_context(&line_edits(&old, &new))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Edit<'a> {
    Keep(&'a str),
    Remove(&'a str),
    Add(&'a str),
}

fn line_edits<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<Edit<'a>> {
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(old, new)| old == new)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    let old_middle = &old[prefix..old.len() - suffix];
    let new_middle = &new[prefix..new.len() - suffix];

    let mut edits = old[..prefix]
        .iter()
        .map(|line| Edit::Keep(line))
        .collect::<Vec<_>>();
    let cells = (old_middle.len() + 1).saturating_mul(new_middle.len() + 1);
    if cells > MAX_TABLE_CELLS {
        edits.extend(old_middle.iter().map(|line| Edit::Remove(line)));
        edits.extend(new_middle.iter().map(|line| Edit::Add(line)));
    } else {
        edits.extend(lcs_edits(old_middle, new_middle));
    }
    edits.extend(
        old[old.len() - suffix..]
            .iter()
            .map(|line| Edit::Keep(line)),
    );
    edits
}

/// Edits from a longest-common-subsequence table; removals come before additions in a change.
fn lcs_edits<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<Edit<'a>> {
    let width = new.len() + 1;
    // `lengths[i * width + j]` is the LCS length of `old[i..]` and `new[j..]`.
    let mut lengths = vec![0_u32; (old.len() + 1) * width];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            lengths[i * width + j] = if old[i] == new[j] {
                lengths[(i + 1) * width + j + 1] + 1
            } else {
                lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut edits = Vec::with_capacity(old.len() + new.len());
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            edits.push(Edit::Keep(old[i]));
            i += 1;
            j += 1;
        } else if lengths[(i + 1) * width + j] >= lengths[i * width + j + 1] {
            edits.push(Edit::Remove(old[i]));
            i += 1;
        } else {
            edits.push(Edit::Add(new[j]));
            j += 1;
        }
    }
    edits.extend(old[i..].iter().map(|line| Edit::Remove(line)));
    edits.extend(new[j..].iter().map(|line| Edit::Add(line)));
    edits
}

/// Keeps changed lines and up to [`CONTEXT_LINES`] of context on each side; longer unchanged runs
/// become one [`DiffLine::Skipped`] marker.
fn collapse_context(edits: &[Edit<'_>]) -> Vec<DiffLine> {
    let changed = edits
        .iter()
        .enumerate()
        .filter(|(_, edit)| !matches!(edit, Edit::Keep(_)))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let near_change = |index: usize| {
        let position = changed.partition_point(|&changed| changed < index);
        let after = changed
            .get(position)
            .is_some_and(|&c| c - index <= CONTEXT_LINES);
        let before = position
            .checked_sub(1)
            .and_then(|previous| changed.get(previous))
            .is_some_and(|&c| index - c <= CONTEXT_LINES);
        after || before
    };
    let mut lines = Vec::new();
    let mut skipped = 0;
    for (index, edit) in edits.iter().enumerate() {
        let line = match edit {
            Edit::Keep(line) if near_change(index) => DiffLine::Context((*line).to_owned()),
            Edit::Keep(_) => {
                skipped += 1;
                continue;
            }
            Edit::Remove(line) => DiffLine::Removed((*line).to_owned()),
            Edit::Add(line) => DiffLine::Added((*line).to_owned()),
        };
        if skipped > 0 {
            lines.push(DiffLine::Skipped(skipped));
            skipped = 0;
        }
        lines.push(line);
    }
    if skipped > 0 && !lines.is_empty() {
        lines.push(DiffLine::Skipped(skipped));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(path: &str, digest: &str, content: &str) -> RevisionFile {
        RevisionFile {
            relative_path: path.to_owned(),
            digest: digest.to_owned(),
            size: content.len() as u64,
            media_type: "text/markdown".to_owned(),
            executable: false,
            content: RevisionFileContent::Text(content.to_owned()),
        }
    }

    fn binary(path: &str, digest: &str) -> RevisionFile {
        RevisionFile {
            relative_path: path.to_owned(),
            digest: digest.to_owned(),
            size: 4,
            media_type: "image/png".to_owned(),
            executable: false,
            content: RevisionFileContent::Binary(vec![0x89, b'P', b'N', b'G']),
        }
    }

    #[test]
    fn a_changed_line_is_a_removal_then_an_addition_inside_its_context() {
        assert_eq!(
            unified_line_diff("a\nb\nc\n", "a\nB\nc\n"),
            vec![
                DiffLine::Context("a".into()),
                DiffLine::Removed("b".into()),
                DiffLine::Added("B".into()),
                DiffLine::Context("c".into()),
            ]
        );
    }

    #[test]
    fn insertions_and_deletions_keep_the_longest_common_lines() {
        assert_eq!(
            unified_line_diff("one\ntwo\nthree", "zero\none\nthree\nfour"),
            vec![
                DiffLine::Added("zero".into()),
                DiffLine::Context("one".into()),
                DiffLine::Removed("two".into()),
                DiffLine::Context("three".into()),
                DiffLine::Added("four".into()),
            ]
        );
    }

    #[test]
    fn long_unchanged_runs_collapse_to_a_skipped_marker() {
        let old = (1..=20).map(|n| n.to_string()).collect::<Vec<_>>();
        let mut new = old.clone();
        new[9] = "ten".into();
        let diff = unified_line_diff(&old.join("\n"), &new.join("\n"));
        assert_eq!(diff.first(), Some(&DiffLine::Skipped(6)));
        assert_eq!(diff.last(), Some(&DiffLine::Skipped(7)));
        assert!(diff.contains(&DiffLine::Removed("10".into())));
        assert!(diff.contains(&DiffLine::Added("ten".into())));
        assert_eq!(
            diff.iter()
                .filter(|line| matches!(line, DiffLine::Context(_)))
                .count(),
            6
        );
    }

    #[test]
    fn identical_text_has_no_lines() {
        assert!(unified_line_diff("same\ntext", "same\ntext").is_empty());
    }

    #[test]
    fn files_are_compared_by_path_and_digest() {
        let selected = [
            text("SKILL.md", "sha256:old", "# Old\n"),
            text("notes.md", "sha256:notes", "kept\n"),
            text("removed.md", "sha256:removed", "gone\n"),
            binary("logo.png", "sha256:logo-old"),
        ];
        let current = [
            text("SKILL.md", "sha256:new", "# New\n"),
            text("notes.md", "sha256:notes", "kept\n"),
            binary("logo.png", "sha256:logo-new"),
            text("added.md", "sha256:added", "new\n"),
        ];
        assert_eq!(
            diff_revision_files(&selected, &current),
            vec![
                FileDiff {
                    relative_path: "SKILL.md".into(),
                    change: FileChange::TextChanged(vec![
                        DiffLine::Removed("# Old".into()),
                        DiffLine::Added("# New".into()),
                    ]),
                },
                FileDiff {
                    relative_path: "notes.md".into(),
                    change: FileChange::Unchanged,
                },
                FileDiff {
                    relative_path: "removed.md".into(),
                    change: FileChange::Removed,
                },
                FileDiff {
                    relative_path: "logo.png".into(),
                    change: FileChange::BinaryChanged,
                },
                FileDiff {
                    relative_path: "added.md".into(),
                    change: FileChange::Added,
                },
            ]
        );
    }
}
