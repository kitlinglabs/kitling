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
    ResourceFilterOperator, ResourceInstructionFilter, ResourcePageRequest, ResourceScope,
    ResourceTagFilter,
};
use crate::recovery::RecoveryOperationSummary;

/// The content of one revision file, as far as a text diff can use it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RevisionFileContent {
    /// The file is valid UTF-8 text.
    Text(String),
    /// The file is not UTF-8 text: its verified bytes. Compare it by digest.
    Binary(Vec<u8>),
}

/// One file of an immutable revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionFile {
    /// Bundle-relative path.
    pub relative_path: String,
    /// Manifest digest of the bytes.
    pub digest: String,
    /// Byte length, at most the canonical per-file limit.
    pub size: u64,
    /// Best-effort media type.
    pub media_type: String,
    /// Whether the file is executable.
    pub executable: bool,
    /// The verified bytes, decoded when they are text.
    pub content: RevisionFileContent,
}

/// The verified files of one revision, bounded by the canonical bundle limits, for diffing a
/// revision against the current head.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionFiles {
    /// The Resource the revision belongs to.
    pub resource_id: ResourceId,
    /// The revision these files belong to.
    pub revision_id: RevisionId,
    /// The revision's bundle digest.
    pub bundle_digest: BundleDigest,
    /// Files in manifest order.
    pub files: Vec<RevisionFile>,
}

/// One discovered source candidate together with its tracking classification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceRefreshCandidate {
    /// Whether the candidate is already represented by canonical library state.
    pub tracking: SourceTracking,
    /// Bounded, read-only native discovery evidence.
    pub candidate: DiscoveryCandidate,
}

/// A recorded native source whose path is no longer present.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MissingTrackedSource {
    /// Canonical resource identity.
    pub resource_id: String,
    /// Canonical resource label used by review surfaces.
    pub resource_name: String,
    /// The recorded source, marked missing only in this observation.
    pub source: NativeSourceRef,
}

/// Complete read-only reconciliation result for supported user and project roots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceRefreshResult {
    /// Bounded discovery summary and diagnostics.
    pub report: domain::discovery::DiscoveryReport,
    /// Discovered artifacts classified against authoritative library state.
    pub candidates: Vec<SourceRefreshCandidate>,
    /// Tracked sources that disappeared and therefore have no discovery candidate.
    pub missing_sources: Vec<MissingTrackedSource>,
    /// Exact roots whose changes can invalidate this observation.
    pub watch_roots: Vec<std::path::PathBuf>,
    /// Edits to Kitling's copies this observation found, still waiting for their quiet period
    /// before they are taken in (docs/library-control-plan.md, Phase 5); `None` when none wait.
    pub settling_edits: Option<SettlingEdits>,
}

/// Copies edited in a harness that become a version once they have been quiet for a while, so
/// a burst of saves makes one version. The host observes `paths` again after `due_in`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettlingEdits {
    /// How long until the first of them has been quiet long enough.
    pub due_in: std::time::Duration,
    /// The edited copies' folders or files, for a localized observation.
    pub paths: Vec<std::path::PathBuf>,
}

/// Bounded metadata for one registered project in the Library catalogue.
///
/// The path remains the authoritative registered folder identity while `folder` is a
/// point-in-time observation of whether that folder can currently be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectSummary {
    /// Stable project identity used by project-scoped targets.
    pub id: String,
    /// Display name chosen when the project was registered.
    pub name: String,
    /// Canonical local folder path recorded by the Library.
    pub path: String,
    /// Whether the registered local folder is there and Kitling may read it.
    pub folder: ProjectFolder,
    /// Whether files adopted from the Project are withheld from other harnesses until the user
    /// trusts it (see [`crate::project_trust`]).
    pub needs_trust: bool,
    /// Whether the user trusts the Project on this machine, so its own harness settings (which
    /// may come from a cloned repository) are read, for one.
    pub trusted: bool,
    /// Committed files in the Project's agent folders that differ from git: changes for the
    /// person to commit. Read from git, never written.
    pub changes_to_commit: Vec<domain::library::ProjectChange>,
}

impl ProjectSummary {
    /// Creates a catalogue entry from authoritative project metadata and one folder observation.
    #[must_use]
    pub fn from_project(project: &Project, folder: ProjectFolder) -> Self {
        Self {
            id: project.id.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            folder,
            needs_trust: false,
            trusted: false,
            changes_to_commit: Vec::new(),
        }
    }
}

/// One observation of a registered Project's folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectFolder {
    /// A folder Kitling can list.
    Present,
    /// Nothing is there, or something that is not a folder.
    Missing,
    /// The folder is there but Kitling may not read it (for example macOS privacy settings
    /// for `~/Documents`), so what it holds is unknown.
    Unreadable,
}

impl ProjectFolder {
    /// Observes the folder at `path` now.
    #[must_use]
    pub fn observe(path: &std::path::Path) -> Self {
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

    /// Whether the folder can be read now.
    #[must_use]
    pub const fn is_present(self) -> bool {
        matches!(self, Self::Present)
    }
}

/// Maximum number of registered projects included in one compact Library read model.
pub const MAX_PROJECT_SUMMARIES: usize = 512;

/// The compact state a menu-bar popover or GPUI view needs without loading full resources.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryStatusReadModel {
    /// The library that produced this model.
    pub library_id: LibraryId,
    /// The generation represented by the model.
    pub generation: Generation,
    /// Number of portable resources in the library.
    pub resource_count: usize,
    /// Number of resources or native sources needing user attention.
    pub attention_count: usize,
    /// The names of the first few Resources needing attention, by name, for a notification
    /// that names them.
    pub attention_names: Vec<String>,
    /// How many Resources need attention; one with several such records counts once.
    pub attention_resource_count: usize,
    /// `Outdated` copies an automatic delivery that is queued or running will bring to the new
    /// version. They are not in `attention_count` until that delivery has finished; one it left
    /// not in sync counts then.
    pub awaiting_delivery_count: usize,
    /// Number of currently installed native targets.
    pub installed_target_count: usize,
    /// Bounded catalogue of registered projects and current local-folder availability.
    pub projects: Vec<ProjectSummary>,
    /// Bounded native Harness observations for runtime and compatibility surfaces.
    pub harnesses: Vec<HarnessObservationSummary>,
    /// Global user instructions shown above the paginated resource list.
    pub global_instructions: Vec<GlobalInstructionEntry>,
    /// Number of admitted operations that have not reached a terminal state.
    pub active_operation_count: usize,
    /// Bounded durable operations that require explicit recovery review.
    pub recovery_operations: Vec<RecoveryOperationSummary>,
    /// The Harness Targets an install can write to now: each supported Harness's user Targets
    /// and every Project's Targets that are available.
    pub targets: Vec<HarnessTarget>,
    /// Bounded durable operations that started and have not finished, newest first.
    pub running_operations: Vec<RunningOperationSummary>,
    /// The tags the Library's Resources carry, by name: the sidebar's Tags, Filters › Tag, and
    /// each tag's page.
    pub tags: Vec<TagSummary>,
    /// How many Resources carry no tag (Filters › Tag › Untagged).
    pub untagged_count: usize,
    /// Pending count for the one-time automatic-sync notice (D1): how many differing harness
    /// copies Kitling backed up into Version history and synced before the notice was dismissed
    /// (`0` when nothing is pending or once dismissed).
    pub auto_sync_notice_count: u64,
}

/// One tag, as its page and the lists of tags show it (docs/library-control-plan.md, Phase 3).
/// A tag exists while a Resource carries it: there is no empty tag.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TagSummary {
    /// The tag, as stored.
    pub name: String,
    /// How many Resources carry it, Instructions included.
    pub resource_count: usize,
    /// Its Skills, Agents and Commands, by name: what the page's Turn off acts on. An
    /// Instruction is never off, so it is left out.
    pub switchable: Vec<TagMember>,
    /// What those that are on cost at the start of every session: the sum of their listing
    /// tokens in the harness where it is largest, with that harness. `None` when none of them
    /// has a known listing.
    pub idle_tokens: Option<(HarnessId, u64)>,
}

/// A Skill, Agent or Command carrying a tag.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TagMember {
    pub resource_id: ResourceId,
    pub name: String,
    pub kind: ResourceKind,
    /// Whether it is off (Turn off).
    pub off: bool,
}

/// One durable operation that started and has not finished.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunningOperationSummary {
    /// Operation kind, such as `mutation` or `install`.
    pub kind: String,
    /// Who started it: `app`, `cli:<name>`, or `agent:<name>`.
    pub actor: String,
    /// When it started, in RFC 3339 form.
    pub started_at: String,
}

/// Minimal metadata for one global user instruction card.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GlobalInstructionEntry {
    /// Revision content identity used to invalidate lazy Settings previews.
    pub bundle_digest: String,
    /// Stable resource identity used to open the existing inspector and editor flows.
    pub id: String,
    /// Native filename shown on the card.
    pub filename: String,
    /// Harnesses where this global instruction is currently available.
    pub harnesses: Vec<HarnessId>,
}

/// The path-free harness evidence published with a compact library read model.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessObservationSummary {
    /// Native harness identity.
    pub harness: HarnessId,
    /// Whether Kitling detected this supported Harness on the device.
    pub detected: bool,
    /// Runtime version evidence from an explicit runtime probe; `NotProbed` when none ran.
    pub runtime_version: HarnessVersionSummary,
    /// Bounded, path-free runtime capability/version evidence from an explicit probe.
    pub runtime_evidence: HarnessRuntimeEvidenceSummary,
    /// Static per-Harness capabilities, reported for inspection; no operation is gated on them.
    pub capabilities: HarnessCapabilitySummary,
}

/// Path-free projection of one bounded runtime metadata probe.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessRuntimeEvidenceSummary {
    /// Version result, including an explicit unknown/unavailable state.
    pub version: HarnessVersionSummary,
    /// Capability result, including an explicit unknown/unavailable state.
    pub capabilities: HarnessCapabilityEvidenceSummary,
    /// Number of candidate files inspected.
    pub files_inspected: usize,
    /// Total bytes read from candidate metadata.
    pub bytes_inspected: u64,
    /// Whether the caller's bounded request prevented further inspection.
    pub truncated: bool,
}

/// Path-free capability evidence from one explicit runtime probe.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HarnessCapabilityEvidenceSummary {
    /// No runtime probe was requested.
    NotProbed,
    /// Capability names read from inert metadata.
    Observed(Vec<String>),
    /// The probe completed without a capability declaration.
    Unknown(String),
    /// The probe could not safely read capability metadata.
    Unavailable(String),
}

/// Runtime version evidence kept intentionally separate from executable harness activation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HarnessVersionSummary {
    /// No runtime probe was performed.
    NotProbed,
    /// A caller supplied a verified runtime version.
    Observed(String),
    /// A probe completed without a version declaration.
    Unknown(String),
    /// A probe was attempted but no usable version was available.
    Unavailable(String),
}

/// Path-free capability projection suitable for compact read models.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessCapabilitySummary {
    /// Native discovery can be performed without writes.
    pub read_only_discovery: CapabilityAvailability,
    /// User-scoped delivery is supported.
    pub user_scope: CapabilityAvailability,
    /// Project-scoped delivery is supported.
    pub project_scope: CapabilityAvailability,
    /// Delivery uses the staged, receipt-backed transaction boundary.
    pub transactional_delivery: CapabilityAvailability,
    /// Unknown native files survive tracked replacement.
    pub preserves_unknown_files: CapabilityAvailability,
}

/// A capability state that does not expose harness-specific implementation types.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapabilityAvailability {
    /// The adapter does not support the capability.
    Unsupported,
    /// The adapter supports the capability.
    Supported,
}

/// Lightweight metadata used to render a resource list without retaining full resources.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceListEntry {
    /// Stable resource identity.
    pub id: ResourceId,
    /// Stable canonical slug used in invocation commands and exports.
    pub slug: ResourceSlug,
    /// Display name.
    pub name: String,
    /// Human-readable description.
    pub description: String,
    /// Resource kind.
    pub kind: ResourceKind,
    /// Number of files in the resource bundle.
    pub file_count: usize,
    /// Number of discovered or adopted native sources.
    pub source_count: usize,
    /// Tags used by the local search affordance.
    pub tags: Vec<String>,
    /// Harnesses where the resource currently has a present source or installation.
    pub available_harnesses: Vec<HarnessId>,
    /// Harnesses whose enabled plugin loads this Skill at user scope (sources plan, Phase 8),
    /// from the plugin inventory as last observed: the Resource is available there though
    /// Kitling keeps no copy.
    pub plugin_harnesses: Vec<HarnessId>,
    /// Detected-source status for the requested harness lens.
    pub harness_source_status: Option<SourceStatus>,
    /// Tracked-installation status for the requested harness lens.
    pub harness_installation_status: Option<InstallationStatus>,
    /// Compact cross-harness activity and context metrics for the selected window.
    pub insights: ResourceInsightSummary,
    /// The head the list read saw, so a Delete from the list names its version without a
    /// detail read. `None` on a row the list read did not produce (an optimistic row).
    pub head: Option<ListedHead>,
    /// Whether the Resource is off (Turn off): no harness loads it. The row says "Off" and its
    /// kind icon dims.
    pub off: bool,
    /// The folder holding the Resource's first native source (present sources first, then by
    /// path), so rows sharing a name can say where each came from. `None` when Kitling holds
    /// the only copy.
    pub origin_summary: Option<String>,
    /// The current version is an edit made to Kitling's copy in a harness, taken in on its own:
    /// the row says "Edited in Claude Code · just now". `None` for any other current version.
    pub edited_in: Option<EditedIn>,
    /// A harness whose copy of Kitling's was changed and waits for the user (its receipt is
    /// `Modified`): the row says "Needs you". `None` when no copy waits.
    pub waiting_edit: Option<HarnessId>,
}

/// Where and when the current version was edited outside Kitling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EditedIn {
    pub harness: HarnessId,
    /// When the version was taken in, in milliseconds since the Unix epoch.
    pub at_ms: i64,
}

/// A listed Resource's head revision and its canonical bundle digest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedHead {
    /// The head revision.
    pub revision_id: RevisionId,
    /// The head's canonical bundle digest.
    pub bundle_digest: BundleDigest,
}

impl ListedHead {
    /// The optimistic precondition naming this exact head.
    #[must_use]
    pub fn precondition(&self) -> domain::lineage::Precondition {
        domain::lineage::Precondition::HeadAndBundle {
            head: self.revision_id.clone(),
            bundle_digest: self.bundle_digest.clone(),
        }
    }
}

/// One bounded page of resource-list metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourcePage {
    /// Library that produced the page.
    pub library_id: LibraryId,
    /// Refresh generation represented by the page.
    pub generation: Generation,
    /// Request query echoed for UI reconciliation.
    pub query: String,
    /// Request kind echoed for UI reconciliation.
    pub kind: Option<ResourceKind>,
    /// Request kind comparison echoed for UI reconciliation.
    pub kind_operator: ResourceFilterOperator,
    /// Request harness echoed for UI reconciliation.
    pub harness: Option<HarnessId>,
    /// Request Harness comparison echoed for UI reconciliation.
    pub harness_operator: ResourceFilterOperator,
    /// Request resource scope echoed for UI reconciliation.
    pub scope: ResourceScope,
    /// Request activity window echoed for UI reconciliation.
    pub activity_window: ActivityWindow,
    /// Request ordering echoed for UI reconciliation.
    pub sort: ResourceSort,
    /// Request instruction visibility echoed for UI reconciliation.
    pub instruction_filter: ResourceInstructionFilter,
    /// Request attention filter echoed for UI reconciliation.
    pub needs_attention: bool,
    /// Request Off filter echoed for UI reconciliation.
    pub only_off: bool,
    /// Request Tag filter echoed for UI reconciliation.
    pub tag: Option<ResourceTagFilter>,
    /// Offset used to produce this page.
    pub offset: usize,
    /// Limit used to produce this page.
    pub limit: usize,
    /// Number of resources matching the request across all pages.
    pub total_count: usize,
    /// Counts by kind across the current search query, independent of the selected kind filter.
    pub kind_counts: [usize; 4],
    /// Non-zero counts per built-in harness across the workspace scope, independent of the
    /// search, kind, and harness filters, in presentation order: the tools in use.
    pub harness_counts: Vec<(HarnessId, usize)>,
    /// Returned resource summaries.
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
            && self.kind_operator == request.kind_operator
            && self.harness == request.harness
            && self.harness_operator == request.harness_operator
            && self.scope == request.scope
            && self.activity_window == request.activity_window
            && self.sort == request.sort
            && self.instruction_filter == request.instruction_filter
            && self.needs_attention == request.needs_attention
            && self.only_off == request.only_off
            && self.tag == request.tag
    }
}

/// A copy an older Kitling made by mistake: a `<slug>-<n>` folder beside a Skill's own folder,
/// holding that Skill's current bytes under the Skill's own name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NumberedCopy {
    pub resource_id: domain::identifiers::ResourceId,
    /// The Skill's display name.
    pub name: String,
    /// The copy's folder, spelled from the home folder when below it.
    pub path: String,
}

/// Verified resource content plus the bounded harness context needed by its detail views.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceDetail {
    /// The hydrated canonical resource.
    pub resource: Resource,
    /// Immutable revision selected as the Resource's current head.
    pub head_revision_id: RevisionId,
    /// Where the head's content came from; `None` for a head recorded before origins.
    pub head_origin: Option<domain::revision::RevisionOrigin>,
    /// Registered projects used to label project-scoped targets.
    pub projects: Vec<Project>,
    /// Current user and project targets derived from the harness environment.
    pub targets: Vec<HarnessTarget>,
    /// `InstallationReceipt` receipts belonging only to this resource.
    pub installation_receipts: Vec<InstallationReceipt>,
    /// Whether a Project the Resource was adopted from withholds it until the user trusts that
    /// Project (decided by [`crate::project_trust`] from this machine's trust records).
    pub withheld_by_project: bool,
    /// Targets the user deselected when installing the Resource; automatic delivery skips them.
    pub excluded_target_ids: Vec<String>,
    /// Whether the Resource is off (Turn off): automatic delivery reaches no Target, present or
    /// future. Never true for an Instruction.
    pub off: bool,
    /// How many permission decisions wait for the user's approval.
    pub awaiting_approval: usize,
    /// The permission approvals the person declined at the Resource's current digests, in path
    /// order: what Allow on its page approves (`LibraryMutation::ApproveFiles` accepts a
    /// declined file). Empty when nothing is declined.
    pub declined_permissions: Vec<domain::trust::FileApproval>,
    /// Targets whose harness loads this Resource from an enabled plugin (sources plan, Phase
    /// 8), decided from the plugin records last observed; automatic delivery skips them.
    pub plugin_provided: Vec<PluginProvidedTarget>,
    /// Targets whose delivery waits for the first plugin observation since the Library opened
    /// (their harness can load plugins, and none was observed yet); automatic delivery skips them
    /// and neither writes nor removes anything there.
    pub plugin_deferred: Vec<String>,
    /// User Targets where the user keeps their own copy of this Resource beside Kitling's
    /// plugin folder (docs/ownership-model-plan.md), until they take it over: their copy wins,
    /// so automatic delivery writes nothing there and the harness never loads both.
    pub own_copy_targets: Vec<String>,
    /// Plugin-provided Targets where Kitling's own copy can be removed on its own (Remove
    /// copy): the copy is unchanged, and removing it takes nothing else with it. Decided by
    /// [`crate::insights::deletion::ResourceDeletionPlan::receipt_removal`], the rule the
    /// removal itself is checked against.
    pub removable_copies: Vec<String>,
    /// Targets whose global instruction file already holds content Kitling did not write for
    /// this Instruction (the user's own file, or another Instruction's copy), so automatic
    /// delivery writes nothing there (Rule 3 of `docs/instructions-scope-plan.md`). Decided
    /// only by the app's detail read, which inspects the files on disk; empty otherwise.
    pub taken_instruction_files: Vec<TakenInstructionFile>,
    /// User Targets this Instruction is delivered to whose Harness reads an override file
    /// instead of the instruction file, because the override exists and is not empty (Codex's
    /// `AGENTS.override.md`, `docs/harness-copies-plan.md` section 1). Decided only by the app's
    /// detail read, which inspects the files on disk; empty otherwise.
    pub instruction_overrides: Vec<InstructionOverride>,
    /// Residual copies of this Resource that automatic sync left alone (error, another Resource's
    /// name, unreadable frontmatter, or untrusted Project). Decided only by the app's detail
    /// read, which inspects the files on disk; empty otherwise.
    pub taken_copies: Vec<TakenCopy>,
    /// Harness copies saved into Version history against the Resource's current head before
    /// syncing Kitling's version over them (one entry per harness, newest first); clears
    /// automatically when the head moves.
    pub recent_saved_copies: Vec<SavedCopyNote>,
}

/// A harness copy Kitling backed up into Version history against the Resource's current head
/// before syncing Kitling's version over it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedCopyNote {
    /// Harness whose copy was saved.
    pub harness: HarnessId,
    /// Saved-copy revision in Version history.
    pub revision_id: RevisionId,
}

/// A Target whose Harness reads `file_name` instead of the instruction file this Instruction is
/// delivered to. Kitling never reads or writes that file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstructionOverride {
    pub target_id: String,
    /// The override file's name as its Harness spec declares it (`AGENTS.override.md`).
    pub file_name: String,
}

/// A Target whose instruction file is taken by content Kitling did not write for this
/// Instruction: the user chooses Replace or Keep.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TakenInstructionFile {
    pub target_id: String,
    /// The file's name as the Harness reads it (`CLAUDE.md`, `AGENTS.md`).
    pub file_name: String,
}

/// The user's own copy of a Resource in one folder, left alone by automatic delivery.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TakenCopy {
    /// The user Targets that deliver to this folder, in the detail's Target order (Codex and
    /// the Harnesses reading `~/.agents/skills` share one copy).
    pub target_ids: Vec<String>,
    /// The copy's path as its Harness reads it.
    pub path: String,
    pub reason: TakenCopyReason,
}

/// Why a copy is the user's own rather than Kitling's to update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TakenCopyReason {
    /// The copy holds edits of the user's (or content Kitling never wrote there).
    OwnEdits,
    /// Kitling tried to update the copy and could not; the reason as planning reported it.
    CouldntUpdate(String),
    /// Another Resource of the same name already holds the folder or file this one would be
    /// delivered to (Claude Code reads Commands and Skills from one plugin folder per name).
    /// Kitling never writes one Resource's version over another's copy.
    NameInUse(OtherResource),
    /// Kitling's copy was edited here, and these other harnesses' copies were edited
    /// differently: the user keeps one of them, or Kitling's version.
    EditedDifferently { others: Vec<HarnessId> },
    /// Kitling's copy was edited here after the Library's version changed `files` too: the
    /// user keeps the copy or the newer version. `update` names the source when the newer
    /// version is an update from it.
    ChangedOnBothSides {
        files: Vec<String>,
        update: Option<String>,
    },
    /// Kitling's copy was edited here and can't be read; why, in plain words ("its frontmatter
    /// isn't valid"). Fixing it in place takes it in.
    Unreadable(String),
    /// Kitling's copy was edited in a Project this Mac doesn't trust: trusting the Project
    /// takes it in.
    UntrustedProject { project_id: String, project: String },
    /// Kitling's copy was edited while agents may not change the Library (Settings › Agent
    /// access), so the user decides: Kitling can't tell a person's edit from an agent's.
    AgentWritesOff,
}

/// Another Resource in the Library, as a taken copy names it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OtherResource {
    pub resource_id: ResourceId,
    pub name: String,
    pub kind: ResourceKind,
}

/// A Target an enabled harness plugin already provides the Resource to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginProvidedTarget {
    pub target_id: String,
    /// The plugin's name in its marketplace: untrusted display text, already made visible.
    pub plugin: String,
    /// The repository its marketplace was added from (`github.com/acme/tools`), when the
    /// harness records it: display text, already made visible.
    pub marketplace_repository: Option<String>,
}

impl ResourceDetail {
    /// The plugin that provides `target_id`, if any.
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
}

impl ResourceDetail {
    /// Returns the optimistic precondition for byte-sensitive work reviewed from this detail:
    /// the observed head revision and its canonical bundle digest.
    #[must_use]
    pub fn precondition(&self) -> domain::lineage::Precondition {
        domain::lineage::Precondition::HeadAndBundle {
            head: self.head_revision_id.clone(),
            bundle_digest: self.resource.bundle_digest.clone(),
        }
    }
}

/// One Resource matched by a [`crate::queries::ResourceSelector`], with the head identity that
/// mutations and proposals must name as their precondition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedResource {
    /// Stable resource identity.
    pub resource_id: ResourceId,
    /// Resource kind.
    pub kind: ResourceKind,
    /// Display name.
    pub name: String,
    /// Stable slug.
    pub slug: String,
    /// Immutable revision selected as the Resource's current head.
    pub head_revision_id: RevisionId,
    /// Canonical bundle digest of the head.
    pub bundle_digest: domain::identifiers::BundleDigest,
    /// Digest of the head's authored fields, the state an agent's etag names.
    pub authored_digest: domain::lineage::AuthoredDigest,
    /// Last canonical update timestamp.
    pub updated_at: String,
}

impl ResolvedResource {
    /// Returns the optimistic precondition naming this exact head.
    #[must_use]
    pub fn precondition(&self) -> domain::lineage::Precondition {
        domain::lineage::Precondition::HeadAndBundle {
            head: self.head_revision_id.clone(),
            bundle_digest: self.bundle_digest.clone(),
        }
    }
}

/// The outcome of resolving one selector.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResourceResolution {
    /// Exactly one Resource matched.
    Resolved(Box<ResolvedResource>),
    /// No Resource of the kind matched.
    NotFound,
    /// Several Resources matched at the same tier; the caller must choose by id.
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
            waiting_edit: None,
        }
    }
}

impl ResourcePage {
    /// Creates an empty page for a library.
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
            kind_operator: request.kind_operator,
            harness: request.harness,
            harness_operator: request.harness_operator,
            scope: request.scope.clone(),
            activity_window: request.activity_window,
            sort: request.sort,
            instruction_filter: request.instruction_filter,
            needs_attention: request.needs_attention,
            only_off: request.only_off,
            tag: request.tag.clone(),
            offset: request.offset,
            limit: request.limit,
            total_count: 0,
            kind_counts: [0; 4],
            harness_counts: Vec::new(),
            entries: Vec::new(),
        }
    }
}

impl LibraryStatusReadModel {
    /// Creates an empty model for a library.
    #[must_use]
    pub fn empty(library_id: LibraryId) -> Self {
        Self {
            library_id,
            generation: Generation::default(),
            resource_count: 0,
            attention_count: 0,
            attention_names: Vec::new(),
            attention_resource_count: 0,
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
            auto_sync_notice_count: 0,
        }
    }
}
