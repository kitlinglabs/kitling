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

/// The line a preview with no flags shows. Never "safe", "verified", or "no issues".
pub const CLEAN_PREVIEW_NOTE: &str = "No flags. Flags are hints. Read what you install.";
/// The honesty line every preview's details show.
pub const FLAGS_ARE_HINTS: &str = "Flags are hints. Read what you install.";
/// The footer every install sheet shows.
pub const HARNESSES_CAN_RUN: &str = "Harnesses can read and run these.";
/// What a preview without a licence says.
pub const NO_LICENCE: &str = "No licence";

/// Where an install comes from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallSource {
    /// A local folder holding one skill.
    Folder { path: String },
}

/// One file the install brings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewFile {
    pub path: String,
    pub size: u64,
    pub executable: bool,
    pub digest: String,
}

/// Why an entry of the source was left out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkippedKind {
    Link,
    SpecialFile,
    VersionControl,
}

/// One entry of the source that is not installed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewSkipped {
    pub path: String,
    pub kind: SkippedKind,
}

/// One Target that receives the Resource unless the user deselects it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewTarget {
    pub target_id: String,
    pub harness: HarnessId,
    pub label: String,
    /// The harness whose own Project folder this Target's skills folder is a link to: the
    /// Target gets that harness's one copy rather than its own.
    pub reads_folder_of: Option<HarnessId>,
}

/// One capability field a file asks for, with its value, for a plain sentence.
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
    /// Whether the values are tools an agent runs without asking (`allowed-tools`, `tools`),
    /// which are asked about tool by tool.
    #[must_use]
    pub fn is_tool_field(&self) -> bool {
        matches!(self.field.as_str(), "allowed-tools" | "tools")
    }
}

/// What a file's permissions ask for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PermissionsAsk {
    /// These capability fields.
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
    /// The file holds capability fields.
    pub permissions: Option<PermissionsAsk>,
}

impl InstallDecision {
    /// The approval answering this file's permissions question, when it has one.
    #[must_use]
    pub fn permissions_approval(&self) -> Option<FileApproval> {
        self.permissions.as_ref().map(|_| FileApproval {
            path: self.path.clone(),
            digest: self.digest.clone(),
            kind: ApprovalKind::Permissions,
        })
    }

    /// Every approval this file's decision asks about.
    #[must_use]
    pub fn approvals(&self) -> Vec<FileApproval> {
        self.permissions_approval().into_iter().collect()
    }
}

/// The files of one Resource that wait for the user's approval, for review on its page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalReview {
    pub resource_id: domain::identifiers::ResourceId,
    /// Display name. Untrusted text.
    pub name: String,
    /// The bundle the decisions were read from.
    pub bundle_digest: BundleDigest,
    /// One per file with unapproved permissions.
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
    /// One per file with a permissions question that is neither allowed nor declined at its
    /// current digest.
    pub decisions: Vec<InstallDecision>,
}

/// Every Resource in the Library whose files' permissions wait for the user.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WaitingApprovals {
    /// One entry per Resource whose files wait, in Resource id order.
    pub resources: Vec<WaitingResource>,
}

impl WaitingApprovals {
    /// How many Resources wait.
    #[must_use]
    pub const fn count(&self) -> usize {
        self.resources.len()
    }
}

/// Why a source cannot be previewed for install, when the reason is the source itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallRefusal {
    /// The source holds no skill.
    NothingToInstall,
    /// The source breaks a bundle rule; the message says which.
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

/// What the empty state says.
pub const NOTHING_TO_INSTALL: &str = "Nothing to install here";

/// The typed refusal of an install into a Project that is not trusted on this machine: a
/// failure's detail holds `project_untrusted:`.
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

/// Why a replaced Resource's harness copy could not leave its folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyChange {
    /// It holds changes made in the harness (or is the person's own link): another try after
    /// the copy is back in step may succeed.
    Edited,
    /// It sits where Kitling may not change it, such as a folder the harness manages itself.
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

/// The detail of a [`COPY_CHANGED`] conflict over `resource_id`'s copy in `harness`.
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

/// The harness, Resource id and change a failure's `detail` names, when it is a
/// [`COPY_CHANGED`] conflict.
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

/// What installing from a source would do, for review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallPreview {
    /// Where the files come from, for one line of a sheet: the folder path, or an upstream
    /// source's identity and member folder.
    pub address: String,
    /// The commit an upstream preview was read at; `None` for a folder.
    pub commit: Option<String>,
    pub kind: ResourceKind,
    pub name: String,
    /// Verbatim from the source: untrusted text, never rendered as Markdown.
    pub description: String,
    /// A Resource of this kind already has this name.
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
    /// For a taken name, the name Keep both installs under: the first free `<slug>-2`,
    /// `<slug>-3`, … of its kind, derived as the import derives it. `None` for a free name.
    pub keep_both_slug: Option<String>,
    /// The digest an install must match.
    pub bundle_digest: BundleDigest,
    pub files: Vec<PreviewFile>,
    pub skipped: Vec<PreviewSkipped>,
    /// Active Targets that would receive the Resource: the Project's when it installs into one,
    /// otherwise user scope. Deselecting all keeps it in the Library.
    pub targets: Vec<PreviewTarget>,
    /// The Project it installs into, by name (the S2 header); `None` for user scope.
    pub project_name: Option<String>,
    /// The Project it was previewed for, by id; `None` for user scope. The install submits
    /// exactly this scope ([`ReviewedInstall::project_id`]).
    pub project_id: Option<String>,
    pub flags: Vec<TrustFlag>,
    pub decisions: Vec<InstallDecision>,
    /// The licence the source names, or `None` for no licence.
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
    /// The Resource Replace may make this member, if any.
    #[must_use]
    pub fn replaceable_id(&self) -> Option<&domain::identifiers::ResourceId> {
        self.replaceable
            .as_ref()
            .and_then(|replaceable| replaceable.as_ref().ok())
    }

    /// The one-line flag summary: the clean note when nothing was flagged.
    #[must_use]
    pub fn flag_summary(&self) -> String {
        match self.flags.len() {
            0 => CLEAN_PREVIEW_NOTE.to_owned(),
            1 => "1 flag".to_owned(),
            count => format!("{count} flags"),
        }
    }
}

/// What the user reviewed and decided, carried by the install.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReviewedInstall {
    /// The previewed bundle digest; install refuses a source that no longer matches.
    pub bundle_digest: Option<BundleDigest>,
    /// Decision rows answered Allow.
    pub allowed: Vec<FileApproval>,
    /// Decision rows answered Don't allow.
    pub declined: Vec<FileApproval>,
    /// Targets the user deselected.
    pub excluded_target_ids: Vec<String>,
    /// The command-line trust request this install answers; it is consumed with the grant.
    pub request_id: Option<String>,
    /// The scope the preview was read for ([`InstallPreview::project_id`]); install refuses a
    /// preview of another scope.
    pub project_id: Option<String>,
}

/// Why a reviewed install does not match its preview.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InstallReviewError {
    /// The source changed since it was reviewed. Nothing is installed.
    #[error("Source changed. Nothing installed.")]
    SourceChanged,
    /// An answer names a file that is not a decision row, or answers one row twice.
    #[error("an answer does not match the review: {0}")]
    UnknownAnswer(String),
    /// A new source's member has a name the Library already uses, and no choice was made.
    #[error("{0} already exists: link, rename, or skip it")]
    NameTaken(String),
    /// A choice that does not fit the member: a link or rename for a name that is free, or a
    /// choice on an update.
    #[error("the choice for {0} does not fit")]
    UnknownChoice(String),
    /// Every member was skipped.
    #[error("Nothing to install here")]
    NothingChosen,
    /// The install names another scope than the one previewed. Nothing is installed.
    #[error("Previewed for another scope. Nothing installed.")]
    ScopeChanged,
}

impl ReviewedInstall {
    /// Whether these answers belong to `preview`: the same digest and scope, and each answer
    /// a decision row of it, answered once. A row left unanswered waits for approval.
    ///
    /// # Errors
    ///
    /// Returns the first mismatch.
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

    /// A copy-changed conflict's detail names the harness, the Resource and why, read back
    /// whole through the backend's prefix; any other detail names nothing.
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
