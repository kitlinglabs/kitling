//! What one version of a Resource changed from another, file by file.
//!
//! Version history (L5 in `design/library-control/wireframes.html`) lists the files added,
//! removed, or changed, their line counts, whether a file became executable, and a bounded
//! unified diff of each text file.
//!
//! Pure: storage reads the pinned bytes of both sides (a Revision and the one before it, or a
//! waiting update's baseline and the current head) and calls [`compare_files`]. Line diffs come
//! from `similar`. The counts always cover every line; the listed lines stop at a
//! [`ChangeBudget`] shared by the whole comparison, and a file cut short says so.

use std::collections::BTreeMap;
use std::time::Duration;

use domain::identifiers::{ResourceId, RevisionId};
use domain::upstream::UpstreamFile;
use similar::{Algorithm, ChangeTag, TextDiff};

use crate::read_models::{RevisionFile, RevisionFileContent};

pub const CONTEXT_LINES: usize = 3;
const DIFF_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChangeBudget {
    lines: usize,
    bytes: usize,
}

impl ChangeBudget {
    pub const READ: Self = Self::new(5_000, 512 * 1024);

    #[must_use]
    pub const fn new(lines: usize, bytes: usize) -> Self {
        Self { lines, bytes }
    }

    const fn take(&mut self, text: &str) -> bool {
        if self.lines == 0 || self.bytes < text.len() {
            self.lines = 0;
            return false;
        }
        self.lines -= 1;
        self.bytes -= text.len();
        true
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionChanges {
    pub resource_id: ResourceId,
    pub revision_id: Option<RevisionId>,
    pub base: Option<RevisionId>,
    /// The description, which is version metadata rather than a file, when it changed.
    pub description: Option<TextChanges>,
    pub files: Vec<FileChanges>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileChanges {
    pub path: String,
    pub presence: FilePresence,
    pub executable: bool,
    pub executable_change: ExecutableChange,
    pub runs_code: bool,
    pub content: ContentChanges,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilePresence {
    Added,
    Removed,
    Kept,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutableChange {
    Unchanged,
    Became,
    NoLonger,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContentChanges {
    Same,
    Binary,
    Text(TextChanges),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextChanges {
    pub added: usize,
    pub removed: usize,
    pub lines: Vec<ChangedLine>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChangedLine {
    Unchanged(String),
    Added(String),
    Removed(String),
    Skipped(usize),
}

impl ChangedLine {
    fn text(&self) -> &str {
        match self {
            Self::Unchanged(text) | Self::Added(text) | Self::Removed(text) => text,
            Self::Skipped(_) => "",
        }
    }
}

#[must_use]
pub fn compare_revisions(
    resource_id: ResourceId,
    revision_id: Option<RevisionId>,
    base: Option<RevisionId>,
    before: &[RevisionFile],
    after: &[RevisionFile],
    descriptions: Option<(&str, &str)>,
) -> RevisionChanges {
    let mut budget = ChangeBudget::READ;
    let description = descriptions
        .filter(|(before, after)| before != after)
        .map(|(before, after)| compare_text(before, after, &mut budget));
    let files = compare_files(before, after, &mut budget);
    RevisionChanges {
        resource_id,
        revision_id,
        base,
        description,
        files,
    }
}

#[must_use]
pub fn upstream_revision_files(files: Vec<UpstreamFile>) -> Vec<RevisionFile> {
    files
        .into_iter()
        .map(|file| RevisionFile {
            digest: domain::digest::sha256_hex(&file.content),
            size: u64::try_from(file.content.len()).unwrap_or(u64::MAX),
            media_type: "application/octet-stream".to_owned(),
            executable: file.executable,
            content: String::from_utf8(file.content).map_or_else(
                |error| RevisionFileContent::Binary(error.into_bytes()),
                RevisionFileContent::Text,
            ),
            relative_path: file.path,
        })
        .collect()
}

fn is_script(file: &RevisionFile) -> bool {
    domain::trust::script_by_name(&file.relative_path, file.executable)
        || match &file.content {
            RevisionFileContent::Text(text) => domain::trust::starts_with_shebang(text.as_bytes()),
            RevisionFileContent::Binary(bytes) => domain::trust::starts_with_shebang(bytes),
        }
}

#[must_use]
pub fn compare_files(
    before: &[RevisionFile],
    after: &[RevisionFile],
    budget: &mut ChangeBudget,
) -> Vec<FileChanges> {
    let mut paths: BTreeMap<&str, (Option<&RevisionFile>, Option<&RevisionFile>)> = BTreeMap::new();
    for file in before {
        paths.entry(&file.relative_path).or_default().0 = Some(file);
    }
    for file in after {
        paths.entry(&file.relative_path).or_default().1 = Some(file);
    }
    paths
        .into_iter()
        .filter_map(|(path, sides)| match sides {
            (Some(old), Some(new)) => {
                let executable_change = match (old.executable, new.executable) {
                    (false, true) => ExecutableChange::Became,
                    (true, false) => ExecutableChange::NoLonger,
                    _ => ExecutableChange::Unchanged,
                };
                let content = match (&old.content, &new.content) {
                    (old, new) if old == new => ContentChanges::Same,
                    (RevisionFileContent::Text(old), RevisionFileContent::Text(new)) => {
                        ContentChanges::Text(compare_text(old, new, budget))
                    }
                    _ => ContentChanges::Binary,
                };
                if content == ContentChanges::Same
                    && executable_change == ExecutableChange::Unchanged
                {
                    return None;
                }
                Some(FileChanges {
                    path: path.to_owned(),
                    presence: FilePresence::Kept,
                    executable: new.executable,
                    executable_change,
                    runs_code: executable_change == ExecutableChange::Became
                        || (is_script(new) && !is_script(old)),
                    content,
                })
            }
            (None, Some(new)) => Some(FileChanges {
                path: path.to_owned(),
                presence: FilePresence::Added,
                executable: new.executable,
                executable_change: ExecutableChange::Unchanged,
                runs_code: is_script(new),
                content: whole_file(&new.content, budget, |text, budget| {
                    compare_text("", text, budget)
                }),
            }),
            (Some(old), None) => Some(FileChanges {
                path: path.to_owned(),
                presence: FilePresence::Removed,
                executable: old.executable,
                executable_change: ExecutableChange::Unchanged,
                runs_code: false,
                content: whole_file(&old.content, budget, |text, budget| {
                    compare_text(text, "", budget)
                }),
            }),
            (None, None) => None,
        })
        .collect()
}

fn whole_file(
    content: &RevisionFileContent,
    budget: &mut ChangeBudget,
    compare: fn(&str, &mut ChangeBudget) -> TextChanges,
) -> ContentChanges {
    match content {
        RevisionFileContent::Binary(_) => ContentChanges::Binary,
        RevisionFileContent::Text(text) => ContentChanges::Text(compare(text, budget)),
    }
}

fn push(changes: &mut TextChanges, line: ChangedLine, budget: &mut ChangeBudget) {
    if changes.truncated {
        return;
    }
    if budget.take(line.text()) {
        changes.lines.push(line);
    } else {
        changes.truncated = true;
    }
}

#[must_use]
pub fn compare_text(before: &str, after: &str, budget: &mut ChangeBudget) -> TextChanges {
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .timeout(DIFF_TIMEOUT)
        .diff_lines(before, after);
    let mut changes = TextChanges::default();
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => changes.added += 1,
            ChangeTag::Delete => changes.removed += 1,
            ChangeTag::Equal => {}
        }
    }
    let old_lines = diff.old_slices().len();
    let mut shown_to = 0;
    for group in diff.grouped_ops(CONTEXT_LINES) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        let start = first.old_range().start;
        if start > shown_to {
            push(&mut changes, ChangedLine::Skipped(start - shown_to), budget);
        }
        for op in &group {
            for change in diff.iter_changes(op) {
                let text = change
                    .value()
                    .trim_end_matches('\n')
                    .trim_end_matches('\r')
                    .to_owned();
                let line = match change.tag() {
                    ChangeTag::Equal => ChangedLine::Unchanged(text),
                    ChangeTag::Insert => ChangedLine::Added(text),
                    ChangeTag::Delete => ChangedLine::Removed(text),
                };
                push(&mut changes, line, budget);
            }
        }
        shown_to = last.old_range().end;
    }
    if changes.added + changes.removed > 0 && old_lines > shown_to {
        push(
            &mut changes,
            ChangedLine::Skipped(old_lines - shown_to),
            budget,
        );
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, content: &str, executable: bool) -> RevisionFile {
        RevisionFile {
            relative_path: path.to_owned(),
            digest: domain::digest::sha256_hex(content),
            size: content.len() as u64,
            media_type: "text/plain".to_owned(),
            executable,
            content: RevisionFileContent::Text(content.to_owned()),
        }
    }

    fn binary(path: &str, bytes: &[u8]) -> RevisionFile {
        RevisionFile {
            relative_path: path.to_owned(),
            digest: domain::digest::sha256_hex(bytes),
            size: bytes.len() as u64,
            media_type: "image/png".to_owned(),
            executable: false,
            content: RevisionFileContent::Binary(bytes.to_vec()),
        }
    }

    fn text(changes: &FileChanges) -> &TextChanges {
        match &changes.content {
            ContentChanges::Text(text) => text,
            other => panic!("{} is not a text change: {other:?}", changes.path),
        }
    }

    fn skill() -> ResourceId {
        ResourceId::try_new("skill").unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn a_changed_file_counts_its_lines_and_keeps_context_around_them() {
        use ChangedLine::{Added, Removed, Skipped, Unchanged};
        let old: String = (1..=20).fold(String::new(), |text, n| text + &format!("line {n}\n"));
        let new = old
            .replace("line 10\n", "line ten\nline 10b\n")
            .replace("line 2\n", "");
        let changes = compare_files(
            &[
                file("SKILL.md", &old, false),
                file("notes.md", "same\n", false),
            ],
            &[
                file("SKILL.md", &new, false),
                file("notes.md", "same\n", false),
            ],
            &mut { ChangeBudget::READ },
        );
        assert_eq!(changes.len(), 1, "notes.md is unchanged: {changes:?}");
        assert_eq!(changes[0].presence, FilePresence::Kept);
        let skill = text(&changes[0]);
        assert_eq!((skill.added, skill.removed), (2, 2));
        assert!(!skill.truncated);
        let line = |n: usize| format!("line {n}");
        assert_eq!(
            skill.lines,
            [
                Unchanged(line(1)),
                Removed(line(2)),
                Unchanged(line(3)),
                Unchanged(line(4)),
                Unchanged(line(5)),
                Skipped(1),
                Unchanged(line(7)),
                Unchanged(line(8)),
                Unchanged(line(9)),
                Removed(line(10)),
                Added("line ten".to_owned()),
                Added("line 10b".to_owned()),
                Unchanged(line(11)),
                Unchanged(line(12)),
                Unchanged(line(13)),
                Skipped(7),
            ]
        );
    }

    #[test]
    fn added_removed_and_binary_files_say_so() {
        let changes = compare_files(
            &[
                file("old.md", "one\ntwo\n", false),
                binary("image.png", &[0x89, b'P', b'N', b'G', 0xff]),
            ],
            &[
                file("scripts/check.sh", "#!/bin/sh\nmake check\n", true),
                binary("image.png", &[0x89, b'P', b'N', b'G', 0xfe]),
            ],
            &mut { ChangeBudget::READ },
        );
        let paths: Vec<&str> = changes.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["image.png", "old.md", "scripts/check.sh"]);
        assert_eq!(changes[0].content, ContentChanges::Binary);
        assert_eq!(changes[0].presence, FilePresence::Kept);
        assert_eq!(changes[1].presence, FilePresence::Removed);
        assert_eq!(
            text(&changes[1]).lines,
            [
                ChangedLine::Removed("one".to_owned()),
                ChangedLine::Removed("two".to_owned())
            ]
        );
        assert_eq!(changes[2].presence, FilePresence::Added);
        assert!(changes[2].executable, "the new script runs as a program");
        assert!(changes[2].runs_code, "a new script is code that runs");
        assert!(!changes[0].runs_code && !changes[1].runs_code);
        assert_eq!((text(&changes[2]).added, text(&changes[2]).removed), (2, 0));
    }

    #[test]
    fn an_executable_bit_change_is_a_change_of_its_own() {
        let script = "#!/bin/sh\necho hi\n";
        let changes = compare_files(
            &[file("run.sh", script, false), file("stop.sh", script, true)],
            &[file("run.sh", script, true), file("stop.sh", script, false)],
            &mut { ChangeBudget::READ },
        );
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].executable_change, ExecutableChange::Became);
        assert!(changes[0].executable);
        assert_eq!(changes[0].content, ContentChanges::Same);
        assert_eq!(changes[1].executable_change, ExecutableChange::NoLonger);
        assert!(!changes[1].executable);
        assert!(changes[0].runs_code, "it became a program");
        assert!(!changes[1].runs_code, "it stopped being one");
    }

    #[test]
    fn a_waiting_update_compares_with_the_current_version() {
        let incoming = upstream_revision_files(vec![
            UpstreamFile {
                path: "SKILL.md".to_owned(),
                content: b"one\ntwo\nthree\n".to_vec(),
                executable: false,
            },
            UpstreamFile {
                path: "check".to_owned(),
                content: b"#!/bin/sh\nmake\n".to_vec(),
                executable: false,
            },
        ]);
        let changes = compare_revisions(
            skill(),
            None,
            None,
            &[file("SKILL.md", "one\nthree\n", false)],
            &incoming,
            Some(("Old words", "New words")),
        );
        let Some(description) = changes.description.as_ref() else {
            panic!("the description changed");
        };
        assert_eq!((description.added, description.removed), (1, 1));
        assert_eq!(changes.files.len(), 2);
        assert_eq!(
            (
                text(&changes.files[0]).added,
                text(&changes.files[0]).removed
            ),
            (1, 0)
        );
        assert_eq!(changes.files[1].presence, FilePresence::Added);
        assert!(
            changes.files[1].runs_code,
            "a #! file runs whatever its mode"
        );
        let same = compare_revisions(skill(), None, None, &[], &[], Some(("Same", "Same")));
        assert_eq!(same.description, None);
    }

    #[test]
    fn a_long_comparison_stops_listing_lines_but_counts_them_all() {
        let long: String = (0..300).fold(String::new(), |text, n| text + &format!("added {n}\n"));
        let mut budget = ChangeBudget::new(200, usize::MAX);
        let changes = compare_files(
            &[],
            &[file("a.md", &long, false), file("b.md", "more\n", false)],
            &mut budget,
        );
        let a = text(&changes[0]);
        assert_eq!(a.added, 300);
        assert_eq!(a.lines.len(), 200);
        assert!(a.truncated);
        let b = text(&changes[1]);
        assert_eq!(b.added, 1);
        assert!(b.lines.is_empty());
        assert!(b.truncated);

        let mut bytes = ChangeBudget::new(usize::MAX, 10);
        let cut = compare_text("", "12345\n67890\nabc\n", &mut bytes);
        assert_eq!(
            cut.lines,
            [
                ChangedLine::Added("12345".to_owned()),
                ChangedLine::Added("67890".to_owned())
            ],
            "the bytes bound stops it too"
        );
        assert!(cut.truncated);
    }
}
