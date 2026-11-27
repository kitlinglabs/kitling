//! Publications: a Skill published into the user's local clone of a marketplace repository.
//!
//! A publication records what Kitling last wrote there (the Revision and the digest of the
//! folder as written), so Kitling can say whether the folder waits to be committed, has an
//! older version, or was changed outside Kitling ([`publication_state`]). Publications are
//! machine-local rows outside authority: a clone path names a folder on this Mac, so they are
//! never exported or synced. Kitling never runs a git command that writes.
//!
//! A publication also marks the Library Resource as the origin of its published folder: a
//! followed marketplace's member at the same repository and folder is the author's own
//! ([`publishing_resource`]), so it is never installed again or offered as an update.

use std::path::PathBuf;

use domain::identifiers::{BundleDigest, ResourceId, RevisionId};
use domain::upstream::{UpstreamPath, UpstreamSourceKind};

/// How the marketplace repository lays out its plugins, as the publication wrote into it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PublicationLayout {
    /// The repository is one plugin: the Skill is `skills/<name>/`.
    Bundle,
    /// Each plugin is a folder: the Skill is a plugin of its own.
    PluginPerFolder,
}

impl PublicationLayout {
    /// The stored spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bundle => "bundle",
            Self::PluginPerFolder => "plugin-per-folder",
        }
    }

    /// Parses [`Self::as_str`]'s spelling.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "bundle" => Some(Self::Bundle),
            "plugin-per-folder" => Some(Self::PluginPerFolder),
            _ => None,
        }
    }
}

/// What a publish does with a Skill folder in the marketplace that differs from what Kitling
/// last published there (or holds someone else's Skill of that name).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OnChangedThere {
    /// Nothing is written: the publish is refused as changed there.
    #[default]
    Refuse,
    /// The user chose Replace with yours: the folder becomes the Skill's files.
    Replace,
}

/// One Skill published into one marketplace clone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Publication {
    pub resource_id: ResourceId,
    /// The absolute path of the user's clone.
    pub clone_path: PathBuf,
    /// Host and owner/repository of the clone's `origin`, when it has one Kitling accepts.
    pub remote_identity: Option<String>,
    /// The Skill's folder relative to the clone, `/`-separated (`skills/ui-ux-review`).
    pub skill_path: String,
    pub layout: PublicationLayout,
    /// Kitling made the clone a marketplace (Make it a marketplace, Start a new marketplace).
    pub created_by_kitling: bool,
    /// The Revision last published.
    pub revision_id: RevisionId,
    /// The digest of the Skill's folder as Kitling wrote it.
    pub files_digest: BundleDigest,
    pub published_at_ms: i64,
}

impl Publication {
    /// The clone's folder name, which names the marketplace in the app ("team-plugins").
    #[must_use]
    pub fn marketplace_name(&self) -> String {
        self.clone_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// What a publication's folder is now, as the Skill's details show it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicationState {
    /// The folder is as Kitling wrote it and git reports changes in it (untracked included):
    /// "team-plugins · waiting for you to commit".
    WaitingToCommit,
    /// The folder is as Kitling wrote it and committed: "team-plugins".
    Published,
    /// The Skill has a newer version than the one published: "Update it there".
    Behind,
    /// The folder differs from what Kitling wrote: "Replace with yours".
    ChangedThere,
    /// The clone or the Skill's folder is gone: "Locate".
    Missing,
}

/// The state of `publication`, from the Skill's head Revision, the digest of its folder in the
/// clone now (`None` when the clone or folder is gone), and whether git reports changes in that
/// folder.
///
/// A folder changed outside Kitling wins over an older version, since updating it would need
/// Replace with yours; an older version wins over waiting to commit, since that is the action.
#[must_use]
pub fn publication_state(
    publication: &Publication,
    head_revision: &RevisionId,
    folder_digest: Option<&BundleDigest>,
    git_reports_changes: bool,
) -> PublicationState {
    match folder_digest {
        None => PublicationState::Missing,
        Some(digest) if *digest != publication.files_digest => PublicationState::ChangedThere,
        Some(_) if *head_revision != publication.revision_id => PublicationState::Behind,
        Some(_) if git_reports_changes => PublicationState::WaitingToCommit,
        Some(_) => PublicationState::Published,
    }
}

/// One change to the publications.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PublicationWrite {
    /// A publish wrote the Skill into the clone: records it, replacing the row of the same
    /// Skill and clone.
    Record(Box<Publication>),
    /// The user removed the row (its folder is gone). The clone is not touched.
    Forget {
        resource_id: ResourceId,
        clone_path: PathBuf,
    },
}

/// The repository and folder a member of a source of `kind` at `path` comes from.
///
/// They are the repository's identity (as `origin_identity` normalises a clone's) and the
/// member's folder relative to the repository root. `None` for a Kitling catalog pick, which
/// has no repository.
#[must_use]
pub fn member_location(
    kind: &UpstreamSourceKind,
    path: Option<&UpstreamPath>,
) -> Option<(String, String)> {
    let (identity, base) = match kind {
        UpstreamSourceKind::Git { url, path, .. } => (url.identity(), path.as_ref()),
        UpstreamSourceKind::Marketplace { location, .. } => {
            (location.url.identity(), location.path.as_ref())
        }
        UpstreamSourceKind::KitlingCatalog { .. } => return None,
    };
    let folder = match (base, path) {
        (Some(base), Some(path)) => format!("{base}/{path}"),
        (Some(base), None) => base.to_string(),
        (None, Some(path)) => path.to_string(),
        (None, None) => String::new(),
    };
    Some((identity, folder))
}

/// The Library Resource that published the member of a source of `kind` at `path`.
///
/// It is a publication into a clone of the same repository at the same folder. That member is
/// the author's own ("Yours"): it is never installed again, and its updates are never offered.
#[must_use]
pub fn publishing_resource<'a>(
    publications: &'a [Publication],
    kind: &UpstreamSourceKind,
    path: Option<&UpstreamPath>,
) -> Option<&'a ResourceId> {
    let (identity, folder) = member_location(kind, path)?;
    publications
        .iter()
        .find(|publication| {
            publication.remote_identity.as_deref() == Some(identity.as_str())
                && publication.skill_path.trim_matches('/') == folder
        })
        .map(|publication| &publication.resource_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::upstream::{ProposedSource, SourceUrl, UpstreamName};

    fn digest(hex: &str) -> BundleDigest {
        BundleDigest::try_new(format!("sha256:{}", hex.repeat(64)))
            .unwrap_or_else(|error| panic!("digest: {error}"))
    }

    fn revision(id: &str) -> RevisionId {
        RevisionId::try_new(id).unwrap_or_else(|error| panic!("revision: {error}"))
    }

    fn publication() -> Publication {
        Publication {
            resource_id: ResourceId::try_new("resource-1")
                .unwrap_or_else(|error| panic!("resource: {error}")),
            clone_path: PathBuf::from("/Users/me/code/team-plugins"),
            remote_identity: Some("github.com/acme/team-plugins".into()),
            skill_path: "skills/ui-ux-review".into(),
            layout: PublicationLayout::Bundle,
            created_by_kitling: true,
            revision_id: revision("revision-1"),
            files_digest: digest("a"),
            published_at_ms: 1,
        }
    }

    #[test]
    fn each_state_follows_from_the_folder_the_head_and_git() {
        let published = publication();
        let (same, other) = (digest("a"), digest("b"));
        let cases = [
            (
                "folder gone",
                "revision-1",
                None,
                false,
                PublicationState::Missing,
            ),
            (
                "folder gone, git changes",
                "revision-1",
                None,
                true,
                PublicationState::Missing,
            ),
            (
                "changed there",
                "revision-1",
                Some(&other),
                false,
                PublicationState::ChangedThere,
            ),
            (
                "changed there and behind",
                "revision-2",
                Some(&other),
                true,
                PublicationState::ChangedThere,
            ),
            (
                "behind",
                "revision-2",
                Some(&same),
                false,
                PublicationState::Behind,
            ),
            (
                "behind and uncommitted",
                "revision-2",
                Some(&same),
                true,
                PublicationState::Behind,
            ),
            (
                "uncommitted",
                "revision-1",
                Some(&same),
                true,
                PublicationState::WaitingToCommit,
            ),
            (
                "committed",
                "revision-1",
                Some(&same),
                false,
                PublicationState::Published,
            ),
        ];
        for (case, head, folder, git, expected) in cases {
            assert_eq!(
                publication_state(&published, &revision(head), folder, git),
                expected,
                "{case}"
            );
        }
    }

    #[test]
    fn the_layout_round_trips_its_stored_spelling() {
        for layout in [
            PublicationLayout::Bundle,
            PublicationLayout::PluginPerFolder,
        ] {
            assert_eq!(PublicationLayout::parse(layout.as_str()), Some(layout));
        }
        assert_eq!(PublicationLayout::parse("bundles"), None);
    }

    fn path(value: &str) -> UpstreamPath {
        UpstreamPath::parse(value).unwrap_or_else(|error| panic!("path: {error}"))
    }

    fn bundle_plugin(url: &str, location: Option<&str>) -> UpstreamSourceKind {
        let parse =
            |path| ProposedSource::parse(url, None, path).unwrap_or_else(|error| panic!("{error}"));
        UpstreamSourceKind::Marketplace {
            catalog: parse(None),
            plugin: UpstreamName::parse("team-plugins")
                .unwrap_or_else(|error| panic!("name: {error}")),
            location: parse(location),
            definition: None,
        }
    }

    #[test]
    fn a_member_at_a_published_folder_of_the_same_repository_is_yours() {
        let publications = [publication()];
        let mine = &publications[0].resource_id;
        let bundle = bundle_plugin("https://GitHub.com/acme/team-plugins.git", None);
        assert_eq!(
            publishing_resource(&publications, &bundle, Some(&path("skills/ui-ux-review"))),
            Some(mine),
            "the repository identity is normalised as a clone's origin is"
        );
        assert_eq!(
            publishing_resource(&publications, &bundle, Some(&path("skills/other"))),
            None,
            "another folder is a teammate's"
        );
        let elsewhere = bundle_plugin("https://github.com/acme/other-plugins", None);
        assert_eq!(
            publishing_resource(
                &publications,
                &elsewhere,
                Some(&path("skills/ui-ux-review"))
            ),
            None,
            "the same folder of another repository is not yours"
        );
        let git = UpstreamSourceKind::Git {
            url: SourceUrl::parse("https://github.com/acme/team-plugins")
                .unwrap_or_else(|error| panic!("url: {error}")),
            path: Some(path("skills")),
            reference: None,
        };
        assert_eq!(
            publishing_resource(&publications, &git, Some(&path("ui-ux-review"))),
            Some(mine),
            "a git source's folder joins the member's"
        );
        let per_folder = bundle_plugin("https://github.com/acme/team-plugins", Some("plugins/x"));
        assert_eq!(
            member_location(&per_folder, Some(&path("skills/x"))),
            Some((
                "github.com/acme/team-plugins".to_owned(),
                "plugins/x/skills/x".to_owned()
            ))
        );
    }
}
