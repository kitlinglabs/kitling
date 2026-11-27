//! Source-agnostic three-way comparison of file lists, with per-file decisions.
//!
//! A three-way plan compares a *baseline* (the files both sides last agreed on), the *canonical*
//! files in the Library, and the *observed* files from the other side: for an upstream source,
//! the incoming upstream files.
//! Nothing here reads or writes a filesystem.

use std::collections::{HashMap, HashSet, hash_map::Entry};

use crate::identifiers::CanonicalRelativePath;
use crate::model_support::deserialize_required_nullable;
use crate::resource::ResourceFile;
use serde::{Deserialize, Serialize};
use thiserror::Error;

// Result of comparing one aspect of a path (or a whole plan) against the baseline.
string_enum!(ThreeWayClassification {
    Unchanged => "unchanged",
    CanonicalOnly => "canonical-only",
    ObservedOnly => "observed-only",
    Conflict => "conflict",
});

// What a plan row describes. A path present on all three sides gets a `Content` row when its
// bytes differ and a separate `Mode` row when its executable bit differs. A path missing (or
// repeated) on any side gets one `Content` row covering the whole file, mode included.
string_enum!(FileAspect {
    Content => "content",
    Mode => "mode",
});

/// The three file lists of one comparison.
#[derive(Clone, Copy, Debug)]
pub struct ThreeWayFiles<'a> {
    pub baseline: &'a [ResourceFile],
    pub canonical: &'a [ResourceFile],
    pub observed: &'a [ResourceFile],
}

/// Selects the canonical or the observed side of one plan row.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum FileChoice {
    #[serde(rename = "canonical")]
    Canonical,
    #[serde(rename = "observed")]
    Observed,
}

/// One explicit decision for one plan row.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDecision {
    pub relative_path: String,
    pub aspect: FileAspect,
    pub choice: FileChoice,
}

/// One changed aspect of one path in a three-way plan.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreeWayChange {
    pub relative_path: String,
    pub aspect: FileAspect,
    pub classification: ThreeWayClassification,
    /// The side a review prefills: the side that changed, or none when both did.
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub default_choice: Option<FileChoice>,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub baseline_digest: Option<String>,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub canonical_digest: Option<String>,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub observed_digest: Option<String>,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub baseline_executable: Option<bool>,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub canonical_executable: Option<bool>,
    #[serde(deserialize_with = "deserialize_required_nullable")]
    pub observed_executable: Option<bool>,
}

impl ThreeWayChange {
    /// Whether the incoming (observed or upstream) side changed this row: only it did, or both
    /// sides did.
    #[must_use]
    pub const fn changed_upstream(&self) -> bool {
        matches!(
            self.classification,
            ThreeWayClassification::ObservedOnly | ThreeWayClassification::Conflict
        )
    }
}

/// Every changed row of a three-way comparison, sorted by path then aspect.
///
/// The plan-level classification summarises the rows: `Unchanged` with no rows, `CanonicalOnly`
/// or `ObservedOnly` when only that side changed, and `Conflict` when both sides changed
/// anything, even different rows. Only a row classified `Conflict` has no default side.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThreeWayPlan {
    pub classification: ThreeWayClassification,
    pub changes: Vec<ThreeWayChange>,
}

/// How rows without an explicit decision are resolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UndecidedRows {
    /// A row without a decision takes its default side; a both-sides row must be decided.
    TakeDefault,
    /// Every row must be decided, as a reviewed resolve requires.
    Refuse,
}

/// Invalid per-file decisions for a three-way plan.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum FileDecisionError {
    #[error("decision path is unsafe: {0}")]
    UnsafePath(String),
    #[error("decision is not part of the plan: {path} ({})", .aspect.wire_value())]
    UnknownRow { path: String, aspect: FileAspect },
    #[error("decision is repeated: {path} ({})", .aspect.wire_value())]
    DuplicateRow { path: String, aspect: FileAspect },
    #[error("row has no decision: {path} ({})", .aspect.wire_value())]
    MissingDecision { path: String, aspect: FileAspect },
    #[error("path is listed more than once on the chosen side: {0}")]
    AmbiguousPath(String),
}

/// One side's entry for a path.
#[derive(Clone, Copy)]
enum SideEntry<'a> {
    Missing,
    File(&'a ResourceFile),
    Duplicate,
}

impl<'a> SideEntry<'a> {
    fn digest(self) -> Option<String> {
        match self {
            Self::File(file) => Some(file.digest.clone()),
            Self::Missing | Self::Duplicate => None,
        }
    }

    const fn executable(self) -> Option<bool> {
        match self {
            Self::File(file) => Some(file.executable),
            Self::Missing | Self::Duplicate => None,
        }
    }

    const fn file(self) -> Option<&'a ResourceFile> {
        match self {
            Self::File(file) => Some(file),
            Self::Missing | Self::Duplicate => None,
        }
    }

    /// Whether two entries hold the same file identity (or are both absent).
    fn matches(self, other: Self) -> bool {
        match (self, other) {
            (Self::Missing, Self::Missing) => true,
            (Self::File(left), Self::File(right)) => left.same_content(right),
            _ => false,
        }
    }
}

/// Indexes one file list by path; a repeated path becomes [`SideEntry::Duplicate`].
fn index_files(files: &[ResourceFile]) -> HashMap<&str, SideEntry<'_>> {
    let mut index = HashMap::with_capacity(files.len());
    for file in files {
        match index.entry(file.relative_path.as_str()) {
            Entry::Vacant(entry) => {
                entry.insert(SideEntry::File(file));
            }
            Entry::Occupied(mut entry) => {
                entry.insert(SideEntry::Duplicate);
            }
        }
    }
    index
}

/// Looks up one path, treating an absent path as [`SideEntry::Missing`].
fn side_entry<'a>(index: &HashMap<&str, SideEntry<'a>>, path: &str) -> SideEntry<'a> {
    index.get(path).copied().unwrap_or(SideEntry::Missing)
}

struct Indexed<'a> {
    baseline: HashMap<&'a str, SideEntry<'a>>,
    canonical: HashMap<&'a str, SideEntry<'a>>,
    observed: HashMap<&'a str, SideEntry<'a>>,
}

impl<'a> Indexed<'a> {
    fn new(files: ThreeWayFiles<'a>) -> Self {
        Self {
            baseline: index_files(files.baseline),
            canonical: index_files(files.canonical),
            observed: index_files(files.observed),
        }
    }

    fn paths(&self) -> Vec<&'a str> {
        let mut paths = self
            .baseline
            .keys()
            .chain(self.canonical.keys())
            .chain(self.observed.keys())
            .copied()
            .collect::<Vec<_>>();
        paths.sort_unstable();
        paths.dedup();
        paths
    }

    fn entries(&self, path: &str) -> [SideEntry<'a>; 3] {
        [
            side_entry(&self.baseline, path),
            side_entry(&self.canonical, path),
            side_entry(&self.observed, path),
        ]
    }

    fn side(&self, choice: FileChoice, path: &str) -> SideEntry<'a> {
        match choice {
            FileChoice::Canonical => side_entry(&self.canonical, path),
            FileChoice::Observed => side_entry(&self.observed, path),
        }
    }

    fn plan(&self) -> ThreeWayPlan {
        let mut changes = Vec::new();
        let (mut canonical_only, mut observed_only, mut conflict) = (false, false, false);
        for path in self.paths() {
            let entries = self.entries(path);
            for (aspect, classification) in classify_path(entries) {
                match classification {
                    ThreeWayClassification::Unchanged => {}
                    ThreeWayClassification::CanonicalOnly => canonical_only = true,
                    ThreeWayClassification::ObservedOnly => observed_only = true,
                    ThreeWayClassification::Conflict => conflict = true,
                }
                let [baseline, canonical, observed] = entries;
                changes.push(ThreeWayChange {
                    relative_path: path.to_owned(),
                    aspect,
                    classification,
                    default_choice: default_choice(classification),
                    baseline_digest: baseline.digest(),
                    canonical_digest: canonical.digest(),
                    observed_digest: observed.digest(),
                    baseline_executable: baseline.executable(),
                    canonical_executable: canonical.executable(),
                    observed_executable: observed.executable(),
                });
            }
        }
        let classification = if conflict || (canonical_only && observed_only) {
            ThreeWayClassification::Conflict
        } else if observed_only {
            ThreeWayClassification::ObservedOnly
        } else if canonical_only {
            ThreeWayClassification::CanonicalOnly
        } else {
            ThreeWayClassification::Unchanged
        };
        ThreeWayPlan {
            classification,
            changes,
        }
    }
}

const fn classify(canonical_changed: bool, observed_changed: bool) -> ThreeWayClassification {
    match (canonical_changed, observed_changed) {
        (false, false) => ThreeWayClassification::Unchanged,
        (true, false) => ThreeWayClassification::CanonicalOnly,
        (false, true) => ThreeWayClassification::ObservedOnly,
        // Even when canonical and observed happen to be equal, both sides changed from the
        // baseline. Without provenance, treating that as an automatic merge is unsafe.
        (true, true) => ThreeWayClassification::Conflict,
    }
}

/// Classifies each aspect of one path, returning `(aspect, classification)` for changed ones.
fn classify_path(entries: [SideEntry<'_>; 3]) -> Vec<(FileAspect, ThreeWayClassification)> {
    let [baseline, canonical, observed] = entries;
    if entries
        .iter()
        .any(|entry| matches!(entry, SideEntry::Duplicate))
    {
        return vec![(FileAspect::Content, ThreeWayClassification::Conflict)];
    }
    let changed = if let (SideEntry::File(base), SideEntry::File(canon), SideEntry::File(obs)) =
        (baseline, canonical, observed)
    {
        let content = classify(base.digest != canon.digest, base.digest != obs.digest);
        let mode = classify(
            base.executable != canon.executable,
            base.executable != obs.executable,
        );
        vec![(FileAspect::Content, content), (FileAspect::Mode, mode)]
    } else {
        vec![(
            FileAspect::Content,
            classify(!canonical.matches(baseline), !observed.matches(baseline)),
        )]
    };
    changed
        .into_iter()
        .filter(|(_, classification)| *classification != ThreeWayClassification::Unchanged)
        .collect()
}

const fn default_choice(classification: ThreeWayClassification) -> Option<FileChoice> {
    match classification {
        ThreeWayClassification::CanonicalOnly => Some(FileChoice::Canonical),
        ThreeWayClassification::ObservedOnly => Some(FileChoice::Observed),
        ThreeWayClassification::Unchanged | ThreeWayClassification::Conflict => None,
    }
}

/// Builds the three-way plan: one row per changed aspect of each path, with its default side.
///
/// A row changed on one side defaults to that side, so an added, removed, or edited file on
/// either side is kept as that side has it. A row changed on both sides has no default.
#[must_use]
pub fn plan_three_way(files: ThreeWayFiles<'_>) -> ThreeWayPlan {
    Indexed::new(files).plan()
}

/// Applies per-file decisions to a three-way comparison and returns the selected files.
///
/// An explicit decision wins. A row without one takes its default side under
/// [`UndecidedRows::TakeDefault`] and is refused under [`UndecidedRows::Refuse`]; a row changed
/// on both sides must always be decided. Unchanged paths keep the canonical file. For a path
/// present on all three sides, the content and mode rows are decided independently, so one
/// side's bytes can carry the other side's executable bit. The result is sorted by path.
///
/// # Errors
///
/// Returns a typed error for an unsafe, unknown, or repeated decision, an undecided row that
/// needs a decision, or a chosen side that lists the path more than once.
pub fn resolve_three_way(
    files: ThreeWayFiles<'_>,
    decisions: &[FileDecision],
    undecided: UndecidedRows,
) -> Result<Vec<ResourceFile>, FileDecisionError> {
    let indexed = Indexed::new(files);
    let plan = indexed.plan();
    let rows = plan
        .changes
        .iter()
        .map(|change| ((change.relative_path.as_str(), change.aspect), change))
        .collect::<HashMap<_, _>>();
    let mut chosen = HashMap::with_capacity(decisions.len());
    for decision in decisions {
        let path = decision.relative_path.as_str();
        if !CanonicalRelativePath::is_valid(path) {
            return Err(FileDecisionError::UnsafePath(path.to_owned()));
        }
        let row = (path, decision.aspect);
        if !rows.contains_key(&row) {
            return Err(FileDecisionError::UnknownRow {
                path: path.to_owned(),
                aspect: decision.aspect,
            });
        }
        if chosen.insert(row, decision.choice).is_some() {
            return Err(FileDecisionError::DuplicateRow {
                path: path.to_owned(),
                aspect: decision.aspect,
            });
        }
    }
    let side_for = |path: &str, aspect: FileAspect| -> Result<FileChoice, FileDecisionError> {
        let Some(row) = rows.get(&(path, aspect)) else {
            return Ok(FileChoice::Canonical);
        };
        let default = match undecided {
            UndecidedRows::TakeDefault => row.default_choice,
            UndecidedRows::Refuse => None,
        };
        chosen
            .get(&(path, aspect))
            .copied()
            .or(default)
            .ok_or_else(|| FileDecisionError::MissingDecision {
                path: path.to_owned(),
                aspect,
            })
    };

    let changed_paths = plan
        .changes
        .iter()
        .map(|change| change.relative_path.as_str())
        .collect::<HashSet<_>>();
    let mut selected = Vec::new();
    for path in indexed.paths() {
        if !changed_paths.contains(path) {
            if let Some(file) = indexed.side(FileChoice::Canonical, path).file() {
                selected.push(file.clone());
            }
            continue;
        }
        let content_side = side_for(path, FileAspect::Content)?;
        let mode_side = side_for(path, FileAspect::Mode)?;
        let mut file = match indexed.side(content_side, path) {
            SideEntry::Missing => continue,
            SideEntry::Duplicate => {
                return Err(FileDecisionError::AmbiguousPath(path.to_owned()));
            }
            SideEntry::File(file) => file.clone(),
        };
        // A mode row exists only when the path is a single file on all three sides.
        if let Some(executable) = indexed.side(mode_side, path).executable() {
            file.executable = executable;
        }
        selected.push(file);
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, digest: &str, executable: bool) -> ResourceFile {
        ResourceFile {
            relative_path: path.into(),
            digest: digest.into(),
            size: 10,
            media_type: "text/plain".into(),
            executable,
        }
    }

    fn decide(path: &str, aspect: FileAspect, choice: FileChoice) -> FileDecision {
        FileDecision {
            relative_path: path.into(),
            aspect,
            choice,
        }
    }

    fn summary(files: &[ResourceFile]) -> Vec<(&str, &str, bool)> {
        files
            .iter()
            .map(|file| {
                (
                    file.relative_path.as_str(),
                    file.digest.as_str(),
                    file.executable,
                )
            })
            .collect()
    }

    #[test]
    fn disjoint_changes_are_prefilled_from_their_side() -> Result<(), FileDecisionError> {
        let baseline = [file("a.md", "a0", false), file("b.md", "b0", false)];
        let canonical = [file("a.md", "a1", false), file("b.md", "b0", false)];
        let observed = [file("a.md", "a0", false), file("b.md", "b1", false)];
        let files = ThreeWayFiles {
            baseline: &baseline,
            canonical: &canonical,
            observed: &observed,
        };
        let plan = plan_three_way(files);
        assert_eq!(plan.classification, ThreeWayClassification::Conflict);
        let defaults = plan
            .changes
            .iter()
            .map(|change| (change.relative_path.as_str(), change.default_choice))
            .collect::<Vec<_>>();
        assert_eq!(
            defaults,
            [
                ("a.md", Some(FileChoice::Canonical)),
                ("b.md", Some(FileChoice::Observed))
            ]
        );
        assert_eq!(
            summary(&resolve_three_way(files, &[], UndecidedRows::TakeDefault)?),
            [("a.md", "a1", false), ("b.md", "b1", false)]
        );
        // An explicit decision overrides the default.
        assert_eq!(
            summary(&resolve_three_way(
                files,
                &[decide("b.md", FileAspect::Content, FileChoice::Canonical)],
                UndecidedRows::TakeDefault,
            )?),
            [("a.md", "a1", false), ("b.md", "b0", false)]
        );
        Ok(())
    }

    #[test]
    fn a_file_added_on_either_side_is_kept() -> Result<(), FileDecisionError> {
        let baseline = [file("SKILL.md", "s0", false)];
        let canonical = [file("SKILL.md", "s0", false), file("mine.md", "m", false)];
        let observed = [file("SKILL.md", "s0", false), file("theirs.sh", "t", true)];
        let files = ThreeWayFiles {
            baseline: &baseline,
            canonical: &canonical,
            observed: &observed,
        };
        assert_eq!(
            summary(&resolve_three_way(files, &[], UndecidedRows::TakeDefault)?),
            [
                ("SKILL.md", "s0", false),
                ("mine.md", "m", false),
                ("theirs.sh", "t", true)
            ]
        );
        Ok(())
    }

    #[test]
    fn a_file_removed_on_one_side_defaults_to_the_removal() -> Result<(), FileDecisionError> {
        let baseline = [file("SKILL.md", "s0", false), file("old.md", "o", false)];
        let canonical = [file("SKILL.md", "s0", false), file("old.md", "o", false)];
        let observed = [file("SKILL.md", "s0", false)];
        let files = ThreeWayFiles {
            baseline: &baseline,
            canonical: &canonical,
            observed: &observed,
        };
        assert_eq!(
            summary(&resolve_three_way(files, &[], UndecidedRows::TakeDefault)?),
            [("SKILL.md", "s0", false)]
        );
        Ok(())
    }

    #[test]
    fn a_both_sides_change_refuses_to_resolve_without_a_decision() -> Result<(), FileDecisionError>
    {
        let baseline = [file("SKILL.md", "s0", false), file("b.md", "b0", false)];
        let canonical = [file("SKILL.md", "s1", false), file("b.md", "b0", false)];
        let observed = [file("SKILL.md", "s2", false), file("b.md", "b1", false)];
        let files = ThreeWayFiles {
            baseline: &baseline,
            canonical: &canonical,
            observed: &observed,
        };
        let plan = plan_three_way(files);
        assert_eq!(
            plan.changes[0].classification,
            ThreeWayClassification::Conflict
        );
        assert_eq!(plan.changes[0].default_choice, None);
        assert_eq!(
            resolve_three_way(files, &[], UndecidedRows::TakeDefault),
            Err(FileDecisionError::MissingDecision {
                path: "SKILL.md".into(),
                aspect: FileAspect::Content,
            })
        );
        assert_eq!(
            summary(&resolve_three_way(
                files,
                &[decide(
                    "SKILL.md",
                    FileAspect::Content,
                    FileChoice::Observed
                )],
                UndecidedRows::TakeDefault,
            )?),
            [("SKILL.md", "s2", false), ("b.md", "b1", false)]
        );
        // The same edit made on both sides is still a decision, not an automatic merge.
        let same = [file("SKILL.md", "s1", false), file("b.md", "b0", false)];
        assert_eq!(
            resolve_three_way(
                ThreeWayFiles {
                    observed: &same,
                    ..files
                },
                &[],
                UndecidedRows::TakeDefault,
            ),
            Err(FileDecisionError::MissingDecision {
                path: "SKILL.md".into(),
                aspect: FileAspect::Content,
            })
        );
        Ok(())
    }

    #[test]
    fn a_mode_only_change_is_its_own_row() -> Result<(), FileDecisionError> {
        let baseline = [file("run.sh", "r0", false)];
        let canonical = [file("run.sh", "r1", false)];
        let observed = [file("run.sh", "r0", true)];
        let files = ThreeWayFiles {
            baseline: &baseline,
            canonical: &canonical,
            observed: &observed,
        };
        let plan = plan_three_way(files);
        let rows = plan
            .changes
            .iter()
            .map(|change| (change.aspect, change.classification))
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                (FileAspect::Content, ThreeWayClassification::CanonicalOnly),
                (FileAspect::Mode, ThreeWayClassification::ObservedOnly),
            ]
        );
        // Canonical bytes with the observed executable bit.
        assert_eq!(
            summary(&resolve_three_way(files, &[], UndecidedRows::TakeDefault)?),
            [("run.sh", "r1", true)]
        );
        assert_eq!(
            summary(&resolve_three_way(
                files,
                &[decide("run.sh", FileAspect::Mode, FileChoice::Canonical)],
                UndecidedRows::TakeDefault,
            )?),
            [("run.sh", "r1", false)]
        );

        let mode_only = [file("run.sh", "r0", true)];
        let plan = plan_three_way(ThreeWayFiles {
            baseline: &baseline,
            canonical: &baseline,
            observed: &mode_only,
        });
        assert_eq!(plan.classification, ThreeWayClassification::ObservedOnly);
        assert_eq!(plan.changes.len(), 1);
        assert_eq!(plan.changes[0].aspect, FileAspect::Mode);
        Ok(())
    }

    #[test]
    fn rejects_unsafe_unknown_and_repeated_decisions() {
        let baseline = [file("a.md", "a0", false)];
        let observed = [file("a.md", "a1", false)];
        let files = ThreeWayFiles {
            baseline: &baseline,
            canonical: &baseline,
            observed: &observed,
        };
        assert_eq!(
            resolve_three_way(
                files,
                &[decide("../a.md", FileAspect::Content, FileChoice::Observed)],
                UndecidedRows::TakeDefault,
            ),
            Err(FileDecisionError::UnsafePath("../a.md".into()))
        );
        assert_eq!(
            resolve_three_way(
                files,
                &[decide("a.md", FileAspect::Mode, FileChoice::Observed)],
                UndecidedRows::TakeDefault,
            ),
            Err(FileDecisionError::UnknownRow {
                path: "a.md".into(),
                aspect: FileAspect::Mode,
            })
        );
        assert_eq!(
            resolve_three_way(
                files,
                &[
                    decide("a.md", FileAspect::Content, FileChoice::Observed),
                    decide("a.md", FileAspect::Content, FileChoice::Canonical),
                ],
                UndecidedRows::TakeDefault,
            ),
            Err(FileDecisionError::DuplicateRow {
                path: "a.md".into(),
                aspect: FileAspect::Content,
            })
        );
    }

    #[test]
    fn a_repeated_path_fails_closed() {
        let baseline = [file("a.md", "a0", false), file("a.md", "a1", false)];
        let single = [file("a.md", "a0", false)];
        let files = ThreeWayFiles {
            baseline: &single,
            canonical: &single,
            observed: &baseline,
        };
        let plan = plan_three_way(files);
        assert_eq!(
            plan.changes[0].classification,
            ThreeWayClassification::Conflict
        );
        assert_eq!(
            resolve_three_way(
                files,
                &[decide("a.md", FileAspect::Content, FileChoice::Observed)],
                UndecidedRows::TakeDefault,
            ),
            Err(FileDecisionError::AmbiguousPath("a.md".into()))
        );
    }

    #[test]
    fn refuse_mode_requires_a_decision_for_every_row() -> Result<(), FileDecisionError> {
        let baseline = [file("run.sh", "r0", false)];
        let canonical = [file("run.sh", "r1", false)];
        let observed = [file("run.sh", "r0", true)];
        let files = ThreeWayFiles {
            baseline: &baseline,
            canonical: &canonical,
            observed: &observed,
        };
        let content = decide("run.sh", FileAspect::Content, FileChoice::Canonical);
        assert_eq!(
            resolve_three_way(files, std::slice::from_ref(&content), UndecidedRows::Refuse),
            Err(FileDecisionError::MissingDecision {
                path: "run.sh".into(),
                aspect: FileAspect::Mode,
            })
        );
        let mode = decide("run.sh", FileAspect::Mode, FileChoice::Observed);
        assert_eq!(
            summary(&resolve_three_way(
                files,
                &[content, mode],
                UndecidedRows::Refuse
            )?),
            [("run.sh", "r1", true)]
        );
        Ok(())
    }

    #[test]
    fn a_file_deleted_on_both_sides_is_a_decision() -> Result<(), FileDecisionError> {
        let baseline = [file("SKILL.md", "s0", false), file("old.md", "o", false)];
        let remaining = [file("SKILL.md", "s0", false)];
        let files = ThreeWayFiles {
            baseline: &baseline,
            canonical: &remaining,
            observed: &remaining,
        };
        let plan = plan_three_way(files);
        assert_eq!(plan.classification, ThreeWayClassification::Conflict);
        assert_eq!(plan.changes.len(), 1);
        assert_eq!(plan.changes[0].default_choice, None);
        assert_eq!(
            resolve_three_way(files, &[], UndecidedRows::TakeDefault),
            Err(FileDecisionError::MissingDecision {
                path: "old.md".into(),
                aspect: FileAspect::Content,
            })
        );
        // Either side resolves to the deletion.
        assert_eq!(
            summary(&resolve_three_way(
                files,
                &[decide("old.md", FileAspect::Content, FileChoice::Observed)],
                UndecidedRows::Refuse
            )?),
            [("SKILL.md", "s0", false)]
        );
        Ok(())
    }
}
