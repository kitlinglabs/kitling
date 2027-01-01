//! Bounded read models published to GPUI and other callers.

use domain::{
    discovery::DiscoveryCandidate,
    harness::HarnessId,
    identifiers::{BundleDigest, ResourceId, ResourceSlug, RevisionId},
    installation::{HarnessTarget, InstallationReceipt, InstallationStatus},
    library::Project,
    resource::{NativeSourceRef, Resource, ResourceKind, SourceStatus, SourceTracking},
};

use crate::ids::{Generation, LibraryId};
use crate::insights::{
    activity::{ActivityWindow, ResourceInsightSummary},
    resource_ordering::ResourceSort,
};
use crate::queries::{
    ResourceInstructionFilter, ResourceOffFilter, ResourcePageRequest, ResourceScope,
    ResourceTagFilter,
};
use crate::recovery::RecoveryOperationSummary;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RevisionFileContent {
    Text(String),
    Binary(Vec<u8>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionFile {
    pub relative_path: String,
    pub digest: String,
    pub size: u64,
    pub media_type: String,
    pub executable: bool,
    pub content: RevisionFileContent,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionFiles {
    pub resource_id: ResourceId,
    pub revision_id: RevisionId,
    pub bundle_digest: BundleDigest,
    pub files: Vec<RevisionFile>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceRefreshCandidate {
    pub tracking: SourceTracking,
    pub candidate: DiscoveryCandidate,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MissingTrackedSource {
    pub resource_id: String,
    pub resource_name: String,
    pub source: NativeSourceRef,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceRefreshResult {
    pub report: domain::discovery::DiscoveryReport,
    pub candidates: Vec<SourceRefreshCandidate>,
    pub missing_sources: Vec<MissingTrackedSource>,
    pub watch_roots: Vec<std::path::PathBuf>,
    pub settling_edits: Option<SettlingEdits>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettlingEdits {
    pub due_in: std::time::Duration,
    pub paths: Vec<std::path::PathBuf>,
}

/// Bounded metadata for one registered project in the Library catalogue.
///
/// The path remains the authoritative registered folder identity while `folder` is a
/// point-in-time observation of whether that folder can currently be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub path: String,
    pub folder: ProjectFolder,
    pub needs_trust: bool,
    pub trusted: bool,
    /// Committed files in the Project's agent folders that differ from git: changes for the
    /// person to commit. Read from git, never written. `None` until git was asked.
    pub changes_to_commit: Option<Vec<domain::library::ProjectChange>>,
}

impl ProjectSummary {
    #[must_use]
    pub fn from_project(project: &Project, folder: ProjectFolder) -> Self {
        Self {
            id: project.id.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            folder,
            needs_trust: false,
            trusted: false,
            changes_to_commit: None,
        }
    }

    /// The changes to commit git is known to have; none until it was asked.
    #[must_use]
    pub fn known_changes(&self) -> &[domain::library::ProjectChange] {
        self.changes_to_commit.as_deref().unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectFolder {
    Present,
    Missing,
    /// The folder is there but Kitling may not read it (for example macOS privacy settings
    /// for `~/Documents`), so what it holds is unknown.
    Unreadable,
    /// macOS is asking the person whether Kitling may read the folder, so nothing is known about
    /// it yet ([`crate::folder_access`]).
    Waiting,
}

impl ProjectFolder {
    /// Opens the folder, which does not return while macOS asks for permission: everyone but
    /// [`crate::folder_access`] asks there.
    #[must_use]
    pub(crate) fn read(path: &std::path::Path) -> Self {
        let missing = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
        match std::fs::metadata(path) {
            Ok(metadata) if !metadata.is_dir() => Self::Missing,
            // A folder whose entries cannot be listed is as unknown as one that cannot be
            // looked at.
            Ok(_) => match std::fs::read_dir(path) {
                Ok(_) => Self::Present,
                Err(error) if missing(&error) => Self::Missing,
                Err(_) => Self::Unreadable,
            },
            Err(error) if missing(&error) || error.kind() == std::io::ErrorKind::NotADirectory => {
                Self::Missing
            }
            Err(_) => Self::Unreadable,
        }
    }

    #[must_use]
    pub const fn is_present(self) -> bool {
        matches!(self, Self::Present)
    }
}

pub const MAX_PROJECT_SUMMARIES: usize = 512;

/// The compact state a menu-bar popover or GPUI view needs without loading full resources.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryStatusReadModel {
    pub library_id: LibraryId,
    pub generation: Generation,
    pub resource_count: usize,
    pub attention_count: usize,
    pub attention_names: Vec<String>,
    pub attention_resource_count: usize,
    /// The Resource needing attention, when it is the only one.
    pub attention_resource: Option<ResourceId>,
    /// `Outdated` copies an automatic delivery that is queued or running will bring to the new
    /// version. They are not in `attention_count` until that delivery has finished; one it left
    /// not in sync counts then.
    pub awaiting_delivery_count: usize,
    pub installed_target_count: usize,
    pub projects: Vec<ProjectSummary>,
    pub harnesses: Vec<HarnessObservationSummary>,
    pub global_instructions: Vec<GlobalInstructionEntry>,
    pub active_operation_count: usize,
    /// Bounded durable operations that require explicit recovery review.
    pub recovery_operations: Vec<RecoveryOperationSummary>,
    pub targets: Vec<HarnessTarget>,
    /// Bounded durable operations that started and have not finished, newest first.
    pub running_operations: Vec<RunningOperationSummary>,
    pub tags: Vec<TagSummary>,
    pub untagged_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TagSummary {
    pub name: String,
    pub resource_count: usize,
}

/// One durable operation that started and has not finished.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunningOperationSummary {
    pub kind: String,
    pub actor: String,
    pub started_at: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GlobalInstructionEntry {
    pub bundle_digest: String,
    pub id: String,
    pub filename: String,
    pub harnesses: Vec<HarnessId>,
    /// The file name of each copy Kitling delivered (`AGENTS.md` for Codex).
    pub delivered_as: Vec<(HarnessId, String)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessObservationSummary {
    pub harness: HarnessId,
    pub detected: bool,
    pub runtime_version: HarnessVersionSummary,
}

/// Runtime version evidence kept intentionally separate from executable harness activation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HarnessVersionSummary {
    NotProbed,
    Observed(String),
    Unknown(String),
    Unavailable(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceListEntry {
    pub id: ResourceId,
    pub slug: ResourceSlug,
    pub name: String,
    pub description: String,
    pub kind: ResourceKind,
    pub file_count: usize,
    pub source_count: usize,
    pub tags: Vec<String>,
    pub available_harnesses: Vec<HarnessId>,
    /// Harnesses whose enabled plugin loads this Skill at user scope, from the plugin inventory
    /// as last observed: the Resource is available there though Kitling keeps no copy.
    pub plugin_harnesses: Vec<HarnessId>,
    pub harness_source_status: Option<SourceStatus>,
    pub harness_installation_status: Option<InstallationStatus>,
    pub insights: ResourceInsightSummary,
    pub head: Option<ListedHead>,
    pub off: bool,
    /// The folder holding the Resource's first native source (present sources first, then by
    /// path), so rows sharing a name can say where each came from. `None` when Kitling holds
    /// the only copy.
    pub origin_summary: Option<String>,
    pub edited_in: Option<EditedIn>,
    /// The marketplace plugin the Resource follows as a member: harnesses get it as
    /// `<plugin>-<slug>` ([`crate::plugin_name::member_name`]).
    pub plugin: Option<String>,
    /// Where each harness loads the Resource from at user scope: Kitling's copy (a receipt) or
    /// the person's own folder or file (a native source). Its name is what the harness knows the
    /// Resource by.
    pub loaded_paths: Vec<(HarnessId, String)>,
    /// Active harnesses that wait for it because something else has its name there, as the last
    /// delivery pass found them.
    pub name_taken_in: Vec<HarnessId>,
    /// What has its name there instead, read from disk; empty unless the page lists only the
    /// Resources that wait ([`ResourcePage::not_synced`]).
    pub name_clashes: Vec<NameClash>,
}

/// One thing that has a Resource's place in some harnesses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NameClash {
    pub harnesses: Vec<HarnessId>,
    pub copy: TakenCopy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EditedIn {
    pub harness: HarnessId,
    pub at_ms: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedHead {
    pub revision_id: RevisionId,
    pub bundle_digest: BundleDigest,
}

impl ListedHead {
    #[must_use]
    pub fn precondition(&self) -> domain::lineage::Precondition {
        domain::lineage::Precondition::HeadAndBundle {
            head: self.revision_id.clone(),
            bundle_digest: self.bundle_digest.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourcePage {
    pub library_id: LibraryId,
    pub generation: Generation,
    pub query: String,
    pub kind: Option<ResourceKind>,
    pub harness: Option<HarnessId>,
    pub scope: ResourceScope,
    pub activity_window: ActivityWindow,
    /// Request ordering echoed for UI reconciliation.
    pub sort: ResourceSort,
    pub instruction_filter: ResourceInstructionFilter,
    pub off_filter: ResourceOffFilter,
    pub tag: Option<ResourceTagFilter>,
    pub source: Option<domain::identifiers::UpstreamSourceId>,
    pub not_synced: bool,
    pub offset: usize,
    pub limit: usize,
    pub total_count: usize,
    /// How many of the query's matches are on, and how many off, whichever `off_filter` lists.
    pub on_count: usize,
    pub off_count: usize,
    pub kind_counts: [usize; 4],
    /// Tag counts and untagged count scoped to the query's kind, scope, status, and other
    /// active filters (ignoring the tag filter itself).
    pub tag_counts: Vec<(String, usize)>,
    pub untagged_count: usize,
    /// How many of the query's matches a harness has something else in the place of, whether or
    /// not `not_synced` lists only those.
    pub not_synced_count: usize,
    pub entries: Vec<ResourceListEntry>,
}

impl ResourcePage {
    /// Returns whether the page belongs to the same logical query as the request.
    ///
    /// Pagination identity is intentionally excluded: callers use this to admit contiguous
    /// pages and to reject a result from an older search, filter, harness, or project lens.
    #[must_use]
    pub fn matches_request(&self, request: &ResourcePageRequest) -> bool {
        self.query == request.query
            && self.kind == request.kind
            && self.harness == request.harness
            && self.scope == request.scope
            && self.activity_window == request.activity_window
            && self.sort == request.sort
            && self.instruction_filter == request.instruction_filter
            && self.off_filter == request.off_filter
            && self.tag == request.tag
            && self.source == request.source
            && self.not_synced == request.not_synced
    }
}

/// What the cleanup of Kitling's copies beside a harness's own plugin did, until the person
/// dismisses its notice.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginDuplicateCleanup {
    /// Unedited copies removed.
    pub removed: usize,
    /// The Resources whose edited copy still stands beside the plugin.
    pub kept: Vec<domain::identifiers::ResourceId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NumberedCopy {
    pub resource_id: domain::identifiers::ResourceId,
    pub name: String,
    pub path: String,
}

/// Which files a [`ResourceDetail`] was read from.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ShownFiles {
    #[default]
    Own,
    /// The Resource's own files in the Library are gone or were changed by something else, so
    /// this shows its current version's saved copy. Only the app's detail read does; every
    /// other read refuses a damaged Resource.
    SavedCopy,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceDetail {
    pub resource: Resource,
    pub head_revision_id: RevisionId,
    pub head_origin: Option<domain::revision::RevisionOrigin>,
    pub projects: Vec<Project>,
    pub targets: Vec<HarnessTarget>,
    pub installation_receipts: Vec<InstallationReceipt>,
    pub withheld_by_project: bool,
    pub excluded_target_ids: Vec<String>,
    /// Whether the Resource is off (Turn off): automatic delivery reaches no Target, present or
    /// future. Never true for an Instruction.
    pub off: bool,
    pub awaiting_approval: usize,
    /// The permission approvals the person declined at the Resource's current digests, in path
    /// order: what Allow on its page approves (`LibraryMutation::ApproveFiles` accepts a
    /// declined file). Empty when nothing is declined.
    pub declined_permissions: Vec<domain::trust::FileApproval>,
    /// Whether at least one unapproved file has permissions that cannot be read or left out, so
    /// the Resource is not delivered to any harness until approved.
    pub permissions_unreadable: bool,
    pub plugin_provided: Vec<PluginProvidedTarget>,
    /// Targets whose delivery waits for the first plugin observation since the Library opened
    /// (their harness can load plugins, and none was observed yet); automatic delivery skips them
    /// and neither writes nor removes anything there.
    pub plugin_deferred: Vec<String>,
    /// Plugins a harness may load a skill of this name from, though Kitling can't tell
    /// whether they are on ([`PluginLoad::unconfirmed`]).
    pub plugin_may_load: Vec<PluginLoad>,
    /// User Targets where the user keeps their own copy of this Resource beside Kitling's
    /// plugin folder, until they take it over: their copy wins, so automatic delivery writes
    /// nothing there and the harness never loads both.
    pub own_copy_targets: Vec<String>,
    /// Plugin-provided Targets where Kitling's own copy can be removed on its own (Remove
    /// copy): the copy is unchanged, and removing it takes nothing else with it. Decided by
    /// [`crate::insights::deletion::ResourceDeletionPlan::receipt_removal`], the rule the
    /// removal itself is checked against.
    pub removable_copies: Vec<String>,
    /// Targets whose global instruction file already holds content Kitling did not write for
    /// this Instruction (the user's own file, or another Instruction's copy), so automatic
    /// delivery writes nothing there. Decided only by the app's detail read, which inspects the
    /// files on disk; empty otherwise.
    pub taken_instruction_files: Vec<TakenInstructionFile>,
    /// User Targets this Instruction is delivered to whose Harness reads an override file
    /// instead of the instruction file, because the override exists and is not empty (Codex's
    /// `AGENTS.override.md`). Decided only by the app's detail read, which inspects the files on
    /// disk; empty otherwise.
    pub instruction_overrides: Vec<InstructionOverride>,
    /// Residual copies of this Resource that automatic sync left alone (error, another Resource's
    /// name, unreadable frontmatter, or untrusted Project). Decided only by the app's detail
    /// read, which inspects the files on disk; empty otherwise.
    pub taken_copies: Vec<TakenCopy>,
    /// Targets where the harness takes the Resource through a link to a copy Kitling keeps in
    /// sync, so that harness gets Kitling's version without a copy of its own. Decided only by
    /// the app's detail read, which inspects the files on disk; empty otherwise.
    pub linked_target_ids: Vec<String>,
    /// Targets the person took the Resource away from whose harness loads it all the same, since
    /// it reads another harness's folder. Decided only by the app's detail read; empty otherwise.
    pub also_loaded: Vec<AlsoLoaded>,
    pub shown_files: ShownFiles,
    /// Harness copies saved into Version history against the Resource's current head before
    /// syncing Kitling's version over them (one entry per harness, newest first); clears
    /// automatically when the head moves.
    pub recent_saved_copies: Vec<SavedCopyNote>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedCopyNote {
    pub harness: HarnessId,
    pub revision_id: RevisionId,
}

/// A Target whose Harness reads `file_name` instead of the instruction file this Instruction is
/// delivered to. Kitling never reads or writes that file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstructionOverride {
    pub target_id: String,
    pub file_name: String,
}

/// "Cursor also loads this from Claude Code".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AlsoLoaded {
    pub target_id: String,
    pub from: HarnessId,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TakenInstructionFile {
    pub target_id: String,
    pub file_name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TakenCopy {
    pub target_ids: Vec<String>,
    pub path: String,
    pub reason: TakenCopyReason,
    /// What the copy holds, for a [`TakenCopyReason::NameTaken`]. Copies in several folders that
    /// hold the same files are one entry, whose `path` is the first of them.
    pub version: Option<CopyVersion>,
}

/// The person's own version of a Resource, as its copies in harness folders hold it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CopyVersion {
    /// Of its files: what [`crate::mutations::LibraryMutation::UseHarnessCopy`] takes.
    pub digest: String,
    /// When the newest file of any of its copies was last changed.
    pub edited_at_ms: Option<i64>,
    /// When the Library's version it differs from was made.
    pub library_changed_at_ms: Option<i64>,
    /// Whether it can become the Library's version: not when the harness writes this kind in
    /// another file format than the Library's file.
    pub can_use: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TakenCopyReason {
    CouldntUpdate(String),
    /// Another Resource of the same name already holds the folder or file this one would be
    /// delivered to, or answers to the name there (Claude Code runs Commands and Skills alike).
    /// Kitling never writes one Resource's version over another's copy.
    NameInUse(OtherResource),
    /// Kitling's copy was edited here and can't be read; why, in plain words ("its frontmatter
    /// isn't valid"). Fixing it in place lets Kitling take it in.
    Unreadable(String),
    /// Kitling's copy was edited in a Project this Mac doesn't trust: trusting the Project
    /// lets Kitling sync it.
    UntrustedProject {
        project_id: String,
        project: String,
    },
    /// The person edited Kitling's copy, and a plugin of the harness now gives it the same item
    /// too, so it loads twice. Keep mine stops Kitling tracking the copy (the file stays); Move
    /// to Trash moves the edited copy to the Trash ([`crate::insights::deletion::ResourceDeletionPlan::changed_copy_trash`]).
    EditedBesidePlugin {
        /// The plugin's name in its marketplace: untrusted display text.
        plugin: String,
        installation_id: String,
    },
    /// Where the harness takes the Resource there is a link to a path that does not exist.
    /// Paths are spelled from home (`~/…`).
    BrokenLink {
        link: String,
        points_to: String,
    },
    /// Where the harness takes the Resource there is a link to a folder outside harness
    /// folders; Kitling never writes through a link. `points_to` is spelled from home.
    LinkOutside {
        points_to: String,
    },
    /// The person's own folder or file already has this name there and holds other content:
    /// Kitling leaves it alone until they rename this item or replace theirs (which saves their
    /// content into Version history first). `path` is spelled from home.
    NameTaken {
        path: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OtherResource {
    pub resource_id: ResourceId,
    pub name: String,
    pub kind: ResourceKind,
    /// Whether this Resource has all it holds, tags and earlier versions too, apart from its
    /// name, and no source updates it: deleting it loses nothing.
    pub is_duplicate: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginProvidedTarget {
    pub target_id: String,
    /// The plugin's name in its marketplace: untrusted display text, already made visible.
    pub plugin: String,
    pub marketplace_repository: Option<String>,
    /// The id the harness knows the plugin by (`release-tools@acme`), for a plugin it loads at
    /// user scope: raw untrusted text, passed to the harness's own command only once it reads as
    /// a plain id. `None` at a Project Target or for a link into a plugin's folder.
    pub plugin_id: Option<String>,
    /// How the harness turns this one skill of the plugin off, when it can (Codex), at user
    /// scope.
    pub switch: Option<SkillSwitch>,
    /// The harness whose plugin this is, when the Target's harness loads another harness's
    /// plugins (Cursor loads Claude Code's): that harness's own command uninstalls it.
    pub from: Option<domain::harness::HarnessId>,
}

/// A skill of a plugin that its harness can turn off on its own while the rest stays on.
///
/// That is Codex's `[[skills.config]] name = "<plugin>:<skill>" enabled = false`, which the
/// harness's own app server writes. Claude Code has no such switch for a plugin's skill.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkillSwitch {
    /// The name the harness knows the skill by (`release-tools:notes`): raw untrusted text,
    /// passed to the harness only once it reads as a plain name.
    pub name: String,
    /// Whether the harness's settings turn the skill off, so it does not load it.
    pub off: bool,
}

/// A harness that loads a Resource from one of its own plugins.
///
/// Kitling never writes into a plugin's folder, so deleting the Resource or turning it off
/// leaves this harness loading it, unless the harness turns that one skill off
/// ([`Self::switch`]). A skill the harness already turns off is listed too
/// ([`SkillSwitch::off`]), so turning the Resource on can turn it on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginLoad {
    pub harness: domain::harness::HarnessId,
    /// The plugin's name in its marketplace: untrusted display text, already made visible.
    pub plugin: String,
    /// The plugin's id in the harness at user scope ([`PluginProvidedTarget::plugin_id`]).
    pub plugin_id: Option<String>,
    /// How the harness turns this one skill off, when it can.
    pub switch: Option<SkillSwitch>,
    /// The harness whose plugin this is, when it is another harness's
    /// ([`PluginProvidedTarget::from`]).
    pub from: Option<domain::harness::HarnessId>,
    /// The harness keeps the plugin but Kitling can't tell whether it is on, and matched the
    /// skill by name only (Cursor's marketplace plugins): it may load it.
    pub unconfirmed: bool,
}

impl PluginLoad {
    /// The harness whose own command uninstalls the plugin: its owner, else the harness itself.
    #[must_use]
    pub fn owner(&self) -> domain::harness::HarnessId {
        self.from.unwrap_or(self.harness)
    }

    /// Whether the harness loads the skill now: not one it turns off.
    #[must_use]
    pub fn loads(&self) -> bool {
        !self.switch.as_ref().is_some_and(|switch| switch.off)
    }
}

impl ResourceDetail {
    #[must_use]
    pub fn plugin_providing(&self, target_id: &str) -> Option<&PluginProvidedTarget> {
        self.plugin_provided
            .iter()
            .find(|provided| provided.target_id == target_id)
    }

    /// Kitling's own copy at `target_id` when it can be removed on its own (see
    /// [`Self::removable_copies`]): the receipt there. A linked alias (Claude Code's link to
    /// the Codex copy) is removable on its own; the copy another receipt links to is not, and
    /// neither is a modified copy or one a native source shares.
    #[must_use]
    pub fn removable_copy(
        &self,
        target_id: &str,
    ) -> Option<&domain::installation::InstallationReceipt> {
        if !self.removable_copies.iter().any(|id| id == target_id) {
            return None;
        }
        self.installation_receipts
            .iter()
            .find(|receipt| receipt.target_id.as_str() == target_id)
    }

    /// Whether Kitling's copy `receipt` asks for no attention because its harness loads the
    /// Resource from a plugin. A copy the user changed (`Modified`) still asks for review, so
    /// the edit stays visible: reconciliation skips a provided Target, so the read model
    /// inspects Kitling's copy there and reports `Modified` in its receipt.
    #[must_use]
    pub fn copy_superseded_by_plugin(
        &self,
        receipt: &domain::installation::InstallationReceipt,
    ) -> bool {
        receipt.status != domain::installation::InstallationStatus::Modified
            && self.plugin_providing(receipt.target_id.as_str()).is_some()
    }

    /// The removal of Kitling's copy at `target_id` from a fresh deletion `plan`, re-checked
    /// against this detail at submit time: the Target is still provided by a plugin, the copy
    /// is still removable on its own, and the plan's removal of it is executable. `None`
    /// otherwise, so nothing is removed on a stale decision.
    #[must_use]
    pub fn plugin_copy_removal(
        &self,
        plan: &crate::insights::deletion::ResourceDeletionPlan,
        target_id: &str,
    ) -> Option<crate::insights::deletion::AvailabilityRemovalPlan> {
        self.plugin_providing(target_id)?;
        let receipt = self.removable_copy(target_id)?;
        plan.receipt_removal(receipt.id.as_str())
            .filter(crate::insights::deletion::AvailabilityRemovalPlan::is_executable)
    }

    /// The Trash move of Kitling's copy at `target_id` that the person edited, from a fresh
    /// deletion `plan` (at the bytes that plan recorded): the Target is still provided by a
    /// plugin and the copy is still Kitling's alone. `None` otherwise.
    #[must_use]
    pub fn plugin_copy_trash(
        &self,
        plan: &crate::insights::deletion::ResourceDeletionPlan,
        target_id: &str,
    ) -> Option<crate::insights::deletion::AvailabilityRemovalPlan> {
        self.plugin_providing(target_id)?;
        let receipt = self.installation_receipts.iter().find(|receipt| {
            receipt.target_id.as_str() == target_id
                && receipt.status == domain::installation::InstallationStatus::Modified
                && receipt.linked_alias.is_none()
        })?;
        plan.changed_copy_trash(receipt.id.as_str())
            .filter(crate::insights::deletion::AvailabilityRemovalPlan::is_executable)
    }
}

impl ResourceDetail {
    #[must_use]
    pub fn precondition(&self) -> domain::lineage::Precondition {
        domain::lineage::Precondition::HeadAndBundle {
            head: self.head_revision_id.clone(),
            bundle_digest: self.resource.bundle_digest.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedResource {
    pub resource_id: ResourceId,
    pub kind: ResourceKind,
    pub name: String,
    pub slug: String,
    pub head_revision_id: RevisionId,
    pub bundle_digest: domain::identifiers::BundleDigest,
    pub authored_digest: domain::lineage::AuthoredDigest,
    pub updated_at: String,
}

impl ResolvedResource {
    #[must_use]
    pub fn precondition(&self) -> domain::lineage::Precondition {
        domain::lineage::Precondition::HeadAndBundle {
            head: self.head_revision_id.clone(),
            bundle_digest: self.bundle_digest.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResourceResolution {
    Resolved(Box<ResolvedResource>),
    NotFound,
    Ambiguous(Vec<ResolvedResource>),
}

impl From<&Resource> for ResourceListEntry {
    fn from(resource: &Resource) -> Self {
        let mut available_harnesses = resource
            .sources
            .iter()
            .filter(|source| source.status != SourceStatus::Missing)
            .map(|source| source.harness)
            .collect::<Vec<HarnessId>>();
        available_harnesses.sort();
        available_harnesses.dedup();
        Self {
            id: resource.id.clone(),
            slug: resource.slug.clone(),
            name: resource.name.clone(),
            description: resource.description.clone(),
            kind: resource.kind,
            file_count: resource.files.len(),
            source_count: resource.sources.len(),
            tags: resource.tags.clone(),
            available_harnesses,
            plugin_harnesses: Vec::new(),
            harness_source_status: None,
            harness_installation_status: None,
            insights: crate::insights::activity::ResourceInsightSummary::empty(
                crate::insights::activity::ActivityWindow::Lifetime,
            ),
            head: None,
            off: false,
            origin_summary: resource
                .sources
                .iter()
                .min_by(|left, right| {
                    (left.status == SourceStatus::Missing, &left.real_path)
                        .cmp(&(right.status == SourceStatus::Missing, &right.real_path))
                })
                .and_then(|source| std::path::Path::new(&source.real_path).parent())
                .map(|folder| folder.display().to_string())
                .filter(|folder| !folder.is_empty()),
            edited_in: None,
            plugin: resource.plugin().map(str::to_owned),
            loaded_paths: Vec::new(),
            name_taken_in: Vec::new(),
            name_clashes: Vec::new(),
        }
    }
}

impl ResourcePage {
    #[must_use]
    pub fn empty(
        library_id: LibraryId,
        generation: Generation,
        request: &ResourcePageRequest,
    ) -> Self {
        Self {
            library_id,
            generation,
            query: request.query.clone(),
            kind: request.kind,
            harness: request.harness,
            scope: request.scope.clone(),
            activity_window: request.activity_window,
            sort: request.sort,
            instruction_filter: request.instruction_filter,
            off_filter: request.off_filter,
            tag: request.tag.clone(),
            source: request.source.clone(),
            not_synced: request.not_synced,
            offset: request.offset,
            limit: request.limit,
            total_count: 0,
            on_count: 0,
            off_count: 0,
            kind_counts: [0; 4],
            tag_counts: Vec::new(),
            untagged_count: 0,
            not_synced_count: 0,
            entries: Vec::new(),
        }
    }
}

impl LibraryStatusReadModel {
    #[must_use]
    pub fn empty(library_id: LibraryId) -> Self {
        Self {
            library_id,
            generation: Generation::default(),
            resource_count: 0,
            attention_count: 0,
            attention_names: Vec::new(),
            attention_resource_count: 0,
            attention_resource: None,
            awaiting_delivery_count: 0,
            installed_target_count: 0,
            projects: Vec::new(),
            harnesses: Vec::new(),
            global_instructions: Vec::new(),
            active_operation_count: 0,
            recovery_operations: Vec::new(),
            targets: Vec::new(),
            running_operations: Vec::new(),
            tags: Vec::new(),
            untagged_count: 0,
        }
    }
}
