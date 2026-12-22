//! The install preview: one read model for every way a Resource is installed. A local folder is
//! the first source; git, marketplace, discovery, and manifest installs reuse it.
//!
//! The preview names every file with its size and mode, every Target that will receive the
//! Resource, the trust flags, the licence, and the description verbatim. What the user reviewed
//! binds the install ([`ReviewedInstall`]): the bundle digest and an answer for every decision
//! row. Install re-reads the source, recomputes the digest, and refuses any mismatch.

use domain::{
    harness::HarnessId,
    identifiers::BundleDigest,
    resource::ResourceKind,
    trust::{ApprovalKind, FileApproval, TrustFlag},
};

pub const CLEAN_PREVIEW_NOTE: &str = "No flags. Flags are hints. Read what you install.";
pub const FLAGS_ARE_HINTS: &str = "Flags are hints. Read what you install.";
pub const HARNESSES_CAN_RUN: &str = "Harnesses can read and run these.";
pub const NO_LICENCE: &str = "No licence";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallSource {
    Folder { path: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewFile {
    pub path: String,
    pub size: u64,
    pub executable: bool,
    pub digest: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkippedKind {
    Link,
    SpecialFile,
    VersionControl,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewSkipped {
    pub path: String,
    pub kind: SkippedKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewTarget {
    pub target_id: String,
    pub harness: HarnessId,
    pub label: String,
    /// The harness whose own Project folder this Target's skills folder is a link to: the
    /// Target gets that harness's one copy rather than its own.
    pub reads_folder_of: Option<HarnessId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Permission {
    pub field: String,
    /// Untrusted text from the file, flattened and shortened for display.
    pub value: String,
    /// The value as separate permissions, in full: each tool of `allowed-tools: "Read, Grep"`
    /// is one. The display value may be cut short, so counting tools reads these. Untrusted
    /// text.
    pub entries: Vec<String>,
}

impl Permission {
    #[must_use]
    pub fn is_tool_field(&self) -> bool {
        matches!(self.field.as_str(), "allowed-tools" | "tools")
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PermissionsAsk {
    Fields(Vec<Permission>),
    /// Its permissions cannot be read; without approval it is not delivered.
    Unreadable,
}

/// One file that needs a decision before it is delivered as it is: keep its permissions.
/// Nothing is preselected. Scripts are delivered as they are and never need one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallDecision {
    pub path: String,
    pub digest: String,
    pub permissions: Option<PermissionsAsk>,
}

impl InstallDecision {
    #[must_use]
    pub fn permissions_approval(&self) -> Option<FileApproval> {
        self.permissions.as_ref().map(|_| FileApproval {
            path: self.path.clone(),
            digest: self.digest.clone(),
            kind: ApprovalKind::Permissions,
        })
    }

    #[must_use]
    pub fn approvals(&self) -> Vec<FileApproval> {
        self.permissions_approval().into_iter().collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalReview {
    pub resource_id: domain::identifiers::ResourceId,
    /// Display name. Untrusted text.
    pub name: String,
    pub bundle_digest: BundleDigest,
    pub decisions: Vec<InstallDecision>,
}

/// One Resource whose current files wait for the user: its row says "Wants more tools" and its
/// details offer Allow and Don't allow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitingResource {
    pub resource_id: domain::identifiers::ResourceId,
    /// Display name. Untrusted text.
    pub name: String,
    pub kind: ResourceKind,
    pub decisions: Vec<InstallDecision>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WaitingApprovals {
    pub resources: Vec<WaitingResource>,
}

impl WaitingApprovals {
    #[must_use]
    pub const fn count(&self) -> usize {
        self.resources.len()
    }
}

/// Why a source cannot be previewed for install, when the reason is the source itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallRefusal {
    NothingToInstall,
    Refused(String),
}

impl std::fmt::Display for InstallRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NothingToInstall => formatter.write_str(NOTHING_TO_INSTALL),
            Self::Refused(message) => formatter.write_str(message),
        }
    }
}

pub const NOTHING_TO_INSTALL: &str = "Nothing to install here";

pub const PROJECT_UNTRUSTED: &str = "project_untrusted";

/// The typed refusal of an install answering a command-line request in another scope.
///
/// A request carries no Project, so it installs for every project; naming one is refused, and a
/// failure's detail holds `request_scope:`.
pub const REQUEST_SCOPE: &str = "request_scope";

/// The typed conflict of a Replace whose target's harness copy changed while the install moved
/// it out of its folder, or that the copy's folder keeps where it is.
///
/// Nothing installed. A failure's detail holds `copy_changed <harness> <resource id>
/// <change>:`; [`copy_changed_detail`] writes it and [`copy_changed_of`] reads it back.
pub const COPY_CHANGED: &str = "copy_changed";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyChange {
    Edited,
    Managed,
}

impl CopyChange {
    const fn wire(self) -> &'static str {
        match self {
            Self::Edited => "edited",
            Self::Managed => "managed",
        }
    }
}

#[must_use]
pub fn copy_changed_detail(
    harness: HarnessId,
    resource_id: &domain::identifiers::ResourceId,
    change: CopyChange,
) -> String {
    format!(
        "{COPY_CHANGED} {harness} {} {}: A copy in your AI tool's folder could not move. Nothing installed.",
        resource_id.as_str(),
        change.wire()
    )
}

#[must_use]
pub fn copy_changed_of(
    detail: &str,
) -> Option<(HarnessId, domain::identifiers::ResourceId, CopyChange)> {
    let (_, rest) = detail.split_once(&format!("{COPY_CHANGED} "))?;
    // A custom harness's key holds a colon, so the detail ends at ": ".
    let (named, _) = rest.split_once(": ")?;
    let (named, change) = named.rsplit_once(' ')?;
    let change = [CopyChange::Edited, CopyChange::Managed]
        .into_iter()
        .find(|candidate| candidate.wire() == change)?;
    let (harness, resource_id) = named.split_once(' ')?;
    Some((
        HarnessId::parse(harness).ok()?,
        domain::identifiers::ResourceId::try_new(resource_id).ok()?,
        change,
    ))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallPreview {
    pub address: String,
    pub commit: Option<String>,
    pub kind: ResourceKind,
    pub name: String,
    /// Verbatim from the source: untrusted text, never rendered as Markdown.
    pub description: String,
    pub name_taken: bool,
    /// That Resource, when it may follow a source with its own files kept (its entrypoint sits
    /// where the member's does, an agent or command is in the member's format, and it has no
    /// copy in a harness folder and follows no source): what a new source's member may link to.
    pub linkable: Option<domain::identifiers::ResourceId>,
    /// For a taken name: that Resource, when Replace may make it this member (it follows the
    /// source and takes the incoming files, format, and entrypoint as its newest version,
    /// keeping its earlier ones), or why it cannot. Its format, its entrypoint's path, and a
    /// source it already follows do not prevent it, since delivery renders the incoming files
    /// for every harness; a harness copy that cannot leave with nothing lost does.
    pub replaceable: Option<Result<domain::identifiers::ResourceId, NotReplaceable>>,
    /// That Resource holds the same content everywhere: its files are exactly these (its bundle
    /// digest is this one), and each of its harness copies holds them as they are or as Kitling
    /// delivers them to that harness. A one-click install then takes it over without asking,
    /// since nothing of the person's is lost.
    pub same_files: bool,
    /// For a taken name: the free one this installs under beside the Library's own (Keep both).
    /// `None` when that is taken too, so the person names it.
    pub keep_both_slug: Option<String>,
    pub bundle_digest: BundleDigest,
    pub files: Vec<PreviewFile>,
    pub skipped: Vec<PreviewSkipped>,
    /// Active Targets that would receive the Resource: the Project's when it installs into one,
    /// otherwise user scope. Deselecting all keeps it in the Library.
    pub targets: Vec<PreviewTarget>,
    pub project_name: Option<String>,
    pub project_id: Option<String>,
    pub flags: Vec<TrustFlag>,
    pub decisions: Vec<InstallDecision>,
    pub licence: Option<String>,
}

/// Why Replace cannot make the Library's Resource of a taken name the incoming one: one of its
/// harness copies would leave its folder with something lost.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotReplaceable {
    /// The copy in this harness holds changes made there, in that harness's own format, which
    /// Kitling cannot keep as a version.
    EditedIn(HarnessId),
    /// The copy in this harness is out of Kitling's reach: it cannot be read, or sits where
    /// Kitling may not change it.
    OutOfReach(HarnessId),
    /// The copy in this harness is the person's own link to files elsewhere. Replacing would
    /// remove their link, so Kitling keeps it and theirs stays.
    Linked(HarnessId),
}

impl InstallPreview {
    #[must_use]
    pub fn replaceable_id(&self) -> Option<&domain::identifiers::ResourceId> {
        self.replaceable
            .as_ref()
            .and_then(|replaceable| replaceable.as_ref().ok())
    }

    #[must_use]
    pub fn flag_summary(&self) -> String {
        match self.flags.len() {
            0 => CLEAN_PREVIEW_NOTE.to_owned(),
            1 => "1 flag".to_owned(),
            count => format!("{count} flags"),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReviewedInstall {
    pub bundle_digest: Option<BundleDigest>,
    pub allowed: Vec<FileApproval>,
    /// Decision rows answered Don't allow.
    pub declined: Vec<FileApproval>,
    pub excluded_target_ids: Vec<String>,
    pub request_id: Option<String>,
    pub project_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InstallReviewError {
    #[error("Source changed. Nothing installed.")]
    SourceChanged,
    #[error("an answer does not match the review: {0}")]
    UnknownAnswer(String),
    #[error("{0} already exists: keep both, link, replace, or skip it")]
    NameTaken(String),
    #[error("the choice for {0} does not fit")]
    UnknownChoice(String),
    #[error("Nothing to install here")]
    NothingChosen,
    #[error("Previewed for another scope. Nothing installed.")]
    ScopeChanged,
}

impl ReviewedInstall {
    pub fn check(&self, preview: &InstallPreview) -> Result<(), InstallReviewError> {
        if self.bundle_digest.as_ref() != Some(&preview.bundle_digest) {
            return Err(InstallReviewError::SourceChanged);
        }
        if self.project_id != preview.project_id {
            return Err(InstallReviewError::ScopeChanged);
        }
        let rows = preview
            .decisions
            .iter()
            .flat_map(InstallDecision::approvals)
            .collect::<std::collections::BTreeSet<_>>();
        let mut answered = std::collections::BTreeSet::new();
        for answer in self.allowed.iter().chain(&self.declined) {
            if !rows.contains(answer) || !answered.insert(answer.clone()) {
                return Err(InstallReviewError::UnknownAnswer(answer.path.clone()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_changed_detail_reads_back_its_harness_and_resource() {
        let resource_id = domain::identifiers::ResourceId::try_new("resource-1")
            .unwrap_or_else(|error| panic!("{error}"));
        for harness in [
            HarnessId::ClaudeCode,
            HarnessId::parse("custom:my-tool").unwrap_or_else(|error| panic!("{error}")),
        ] {
            for change in [CopyChange::Edited, CopyChange::Managed] {
                let detail = format!(
                    "SQLite authoring failed: {}",
                    copy_changed_detail(harness, &resource_id, change)
                );
                assert_eq!(
                    copy_changed_of(&detail),
                    Some((harness, resource_id.clone(), change))
                );
            }
        }
        assert_eq!(copy_changed_of("source changed: nothing"), None);
    }

    fn preview(decisions: Vec<InstallDecision>) -> InstallPreview {
        InstallPreview {
            address: "/tmp/x".into(),
            commit: None,
            kind: ResourceKind::Skill,
            name: "x".into(),
            description: String::new(),
            name_taken: false,
            linkable: None,
            replaceable: None,
            same_files: false,
            keep_both_slug: None,
            bundle_digest: crate::test_support::test_id(format!("sha256:{}", "a".repeat(64))),
            files: Vec::new(),
            skipped: Vec::new(),
            targets: Vec::new(),
            project_name: None,
            project_id: None,
            flags: Vec::new(),
            decisions,
            licence: None,
        }
    }

    #[test]
    fn each_answer_is_a_decision_answered_once_against_the_reviewed_digest() {
        let decision = InstallDecision {
            path: "SKILL.md".into(),
            digest: "d2".into(),
            permissions: Some(PermissionsAsk::Fields(vec![Permission {
                field: "allowed-tools".into(),
                value: "Bash(*)".into(),
                entries: vec!["Bash(*)".into()],
            }])),
        };
        let preview = preview(vec![decision.clone()]);
        let Some(permissions) = decision.permissions_approval() else {
            panic!("the file asks about its permissions");
        };
        let mut reviewed = ReviewedInstall {
            bundle_digest: Some(preview.bundle_digest.clone()),
            ..ReviewedInstall::default()
        };
        assert_eq!(
            reviewed.check(&preview),
            Ok(()),
            "a row left unanswered waits for approval"
        );
        reviewed.allowed.push(FileApproval {
            kind: ApprovalKind::Executable,
            ..permissions.clone()
        });
        assert!(
            matches!(
                reviewed.check(&preview),
                Err(InstallReviewError::UnknownAnswer(_))
            ),
            "scripts are never asked about"
        );
        reviewed.allowed.clear();
        reviewed.declined.push(permissions.clone());
        assert_eq!(reviewed.check(&preview), Ok(()), "decline the permissions");
        reviewed.allowed.push(permissions);
        assert!(matches!(
            reviewed.check(&preview),
            Err(InstallReviewError::UnknownAnswer(_))
        ));
        let stale = ReviewedInstall {
            bundle_digest: Some(crate::test_support::test_id(format!(
                "sha256:{}",
                "b".repeat(64)
            ))),
            ..ReviewedInstall::default()
        };
        assert_eq!(
            stale.check(&preview),
            Err(InstallReviewError::SourceChanged)
        );
    }

    #[test]
    fn an_install_into_another_scope_than_previewed_is_refused() {
        let mut previewed = preview(Vec::new());
        previewed.project_id = Some("project-a".into());
        let mut reviewed = ReviewedInstall {
            bundle_digest: Some(previewed.bundle_digest.clone()),
            project_id: Some("project-a".into()),
            ..ReviewedInstall::default()
        };
        assert_eq!(reviewed.check(&previewed), Ok(()));
        for other in [None, Some("project-b".to_owned())] {
            reviewed.project_id = other;
            assert_eq!(
                reviewed.check(&previewed),
                Err(InstallReviewError::ScopeChanged)
            );
        }
        previewed.project_id = None;
        assert_eq!(
            reviewed.check(&previewed),
            Err(InstallReviewError::ScopeChanged),
            "a user-scope preview never installs into a Project"
        );
    }

    #[test]
    fn preview_copy_never_reassures() {
        let clean = preview(Vec::new());
        for text in [
            clean.flag_summary(),
            CLEAN_PREVIEW_NOTE.to_owned(),
            FLAGS_ARE_HINTS.to_owned(),
            HARNESSES_CAN_RUN.to_owned(),
            NO_LICENCE.to_owned(),
        ] {
            let lower = text.to_lowercase();
            for word in ["safe", "verified", "no issues"] {
                assert!(!lower.contains(word), "{text}");
            }
        }
    }
}
