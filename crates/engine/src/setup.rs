//! What Setup shows before it delivers, the choices made there, and undoing it.

use crate::revision_changes::RevisionChanges;
use domain::harness::HarnessId;
use domain::identifiers::ResourceSlug;
use domain::resource::ResourceKind;
use serde::{Deserialize, Serialize};

/// What Setup would do with the chosen harnesses, found without writing anything.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SetupPreview {
    /// Every file or folder of a harness Setup looked at, by path.
    pub files: Vec<SetupFile>,
    /// One name with different content in different places.
    pub questions: Vec<SetupQuestion>,
    /// What a chosen harness has no place for, by harness.
    pub skipped: Vec<SetupSkipped>,
    /// How many items the Library lists once Setup is done, as `resource_count` counts them.
    pub library_items: usize,
}

/// An item `harness` won't get, because it takes none of its kind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupSkipped {
    pub harness: HarnessId,
    pub kind: ResourceKind,
    pub name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupFile {
    /// The chosen harnesses that load it.
    pub harnesses: Vec<HarnessId>,
    pub kind: ResourceKind,
    pub name: String,
    pub path: String,
    pub outcome: SetupOutcome,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupOutcome {
    /// The person's own copy, left as it is.
    Kept,
    /// A new copy, written there.
    Added,
    /// The person's own file has the name there, so nothing is delivered until they answer.
    Waits,
}

/// One name the chosen harnesses have with different content.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupQuestion {
    pub kind: ResourceKind,
    pub slug: ResourceSlug,
    /// The versions, the one adoption picks first. That one has no place when only the Library
    /// holds it.
    pub versions: Vec<SetupVersion>,
    /// The version used unless the person chooses another: the one edited last, never one only
    /// an earlier Kitling's own folder has while there is another.
    pub suggested: usize,
}

/// One version of a name: the places that hold it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupVersion {
    pub harnesses: Vec<HarnessId>,
    pub paths: Vec<String>,
    /// The name this version takes when both are kept; the first keeps its own.
    pub slug: ResourceSlug,
    /// When a file of it was last changed, in milliseconds since the epoch.
    pub edited_at_ms: Option<i64>,
    /// What differs from the first version; `None` for that one, and when a side can't be read.
    pub changes: Option<RevisionChanges>,
}

impl SetupQuestion {
    #[must_use]
    pub fn use_version(&self, version: usize) -> Option<SetupChoice> {
        let path = self.versions.get(version)?.paths.first().cloned();
        let replaces = self
            .versions
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != version)
            .flat_map(|(_, other)| other.paths.iter().cloned())
            .collect();
        Some(SetupChoice {
            kind: self.kind,
            slug: self.slug.clone(),
            chosen: SetupChosen::Use { path, replaces },
        })
    }

    #[must_use]
    pub fn keep_all(&self) -> SetupChoice {
        SetupChoice {
            kind: self.kind,
            slug: self.slug.clone(),
            chosen: SetupChosen::KeepAll {
                others: self
                    .versions
                    .iter()
                    .skip(1)
                    .map(|version| KeptVersion {
                        paths: version.paths.clone(),
                        slug: version.slug.clone(),
                    })
                    .collect(),
            },
        }
    }
}

/// The person's answer to a [`SetupQuestion`], recorded before anything is written.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetupChoice {
    pub kind: ResourceKind,
    pub slug: ResourceSlug,
    pub chosen: SetupChosen,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum SetupChosen {
    /// The version at `path` becomes the item and replaces the others, whose content is saved
    /// to Version history first.
    /// `None` is the version already in the Library.
    Use {
        path: Option<String>,
        /// Where the other versions are.
        replaces: Vec<String>,
    },
    /// Each other version becomes an item of its own, where it is, under its own name.
    KeepAll { others: Vec<KeptVersion> },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeptVersion {
    pub paths: Vec<String>,
    pub slug: ResourceSlug,
}

/// A choice that is not carried out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnsettledChoice {
    pub kind: ResourceKind,
    pub slug: ResourceSlug,
    /// It can't be: another item has a folder it is about. Any other is tried again.
    pub refused: bool,
}

/// What undoing Setup did.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SetupUndone {
    /// Copies Kitling had added, now gone.
    pub removed: usize,
    /// Originals put back.
    pub restored: usize,
    /// Copies edited since Kitling wrote them, left where they are.
    pub kept: Vec<KeptCopy>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeptCopy {
    pub path: String,
    /// Where the exact original is that Kitling had replaced there; `None` when it added the copy.
    pub original: Option<String>,
}
