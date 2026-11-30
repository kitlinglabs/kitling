//! The operation ledger kinds this build writes. Every ledger writer names its kind through
//! these constants, and the macro also lists them all in `WRITTEN`, so none can be left out.
//!
//! `operations.kind` has no `CHECK`, so adding a kind needs no schema change. A test writes every
//! kind in `WRITTEN` into a fresh Library and reads it back.

macro_rules! operation_kinds {
    ($($name:ident = $wire:literal,)*) => {
        $(pub(crate) const $name: &str = $wire;)*

        /// Every kind above.
        #[cfg(test)]
        pub(crate) const WRITTEN: &[&str] = &[$($name),*];
    };
}

operation_kinds! {
    CREATE_RESOURCE = "create-resource",
    UPDATE_RESOURCE = "update-resource",
    RESTORE_REVISION = "restore-revision",
    SAVE_ATTEMPT = "save-attempt",
    PUBLISH_ATTEMPT = "publish-attempt",
    IMPORT_RESOURCE = "import-resource",
    ADD_PROJECT = "add-project",
    REMOVE_PROJECT = "remove-project",
    TRUST_PROJECT = "trust-project",
    ADOPT_NATIVE_RESOURCES = "adopt-native-resources",
    INSTALL = "install",
    INSTALL_LINKED_GROUP = "install-linked-group",
    REMOVE_AVAILABILITY = "remove-availability",
    DELETE_RESOURCE = "delete-resource",
    RESOLVE_RECOVERY = "resolve-recovery",
    EXPORT_PORTABLE_PACKAGE = "export-portable-package",
    IMPORT_PORTABLE_PACKAGE = "import-portable-package",
    CLEAR_ACTIVITY_HISTORY = "clear-activity-history",
    IMPORT_FOLDER = "import-folder",
    APPROVE_FILES = "approve-files",
    INCLUDE_TARGET = "include-target",
    TURN_OFF = "turn-off",
    TURN_ON = "turn-on",
    TAG_RESOURCES = "tag-resources",
    INSTALL_FROM_UPSTREAM = "install-from-upstream",
    RESOLVE_UPSTREAM = "resolve-upstream",
    STOP_UPSTREAM_UPDATES = "stop-upstream-updates",
    REMOVE_UPSTREAM_SOURCE = "remove-upstream-source",
    CREATE_CONTEXT_COLLECTION = "create-context-collection",
    UPDATE_CONTEXT_COLLECTION = "update-context-collection",
    DELETE_CONTEXT_COLLECTION = "delete-context-collection",
    CREATE_CONTEXT_DOCUMENT = "create-context-document",
    UPDATE_CONTEXT_DOCUMENT = "update-context-document",
    DELETE_CONTEXT_DOCUMENT = "delete-context-document",
    ADD_CONTEXT_FILE = "add-context-file",
    REMOVE_CONTEXT_FILE = "remove-context-file",
    REFRESH_CONTEXT_FILE = "refresh-context-file",
    SAVE_CONTEXT = "save-context",
    PROPOSE_CONTEXT = "propose-context",
    DISMISS_PROPOSAL = "dismiss-proposal",
    PROPOSE_TRUST = "propose-trust",
    PROPOSE_SOURCE = "propose-source",
    CREATE_PROMPT = "create-prompt",
    UPDATE_PROMPT = "update-prompt",
    DELETE_PROMPT = "delete-prompt",
    PROPOSE_PROMPT = "propose-prompt",
}

/// The evidence `mutation` a Harness instruction create records under [`CREATE_RESOURCE`].
pub(crate) const CREATE_HARNESS_INSTRUCTION: &str = "create-harness-instruction";

/// The evidence `mutation` Keep (a taken instruction file's Target excluded) records under
/// [`INCLUDE_TARGET`]: both are one delivery choice, so no new kind is needed.
pub(crate) const EXCLUDE_TARGET: &str = "exclude-target";

/// The evidence `mutation` Don't allow (files declined) records under [`APPROVE_FILES`]: both
/// answer the same questions, so no new kind is needed.
pub(crate) const DECLINE_FILES: &str = "decline-files";

/// The evidence `mutation` Allow (the permissions an agent's change asked for) records under
/// [`APPROVE_FILES`]: it approves an entrypoint's permissions, so no new kind is needed.
pub(crate) const ALLOW_REQUESTED_PERMISSIONS: &str = "allow-requested-permissions";

/// The evidence `mutation` earlier builds recorded under [`APPROVE_FILES`] for Keep both on a
/// name clash. Nothing records it now; a Library's ledger may still hold one, so it still reads.
const ANSWER_NAME_CLASH: &str = "answer-name-clash";

/// The evidence `mutation` pausing or resuming one member's updates records under
/// [`STOP_UPSTREAM_UPDATES`]: both decide how one member follows its source, so no new kind is
/// needed.
pub(crate) const SET_UPSTREAM_UPDATES: &str = "set-upstream-updates";

/// The evidence `mutation` taking an update one member did not take records under
/// [`RESOLVE_UPSTREAM`]: it writes the source's files at its pin, as a resolve does.
pub(crate) const USE_SOURCE_VERSION: &str = "use-source-version";

/// The evidence `mutation` Keep and its Undo (a Resource Usage suggests deleting, kept at its
/// current content) record under [`INCLUDE_TARGET`]: like a delivery choice, it is a machine-local
/// decision about one Resource with no harness files to recover, so no new kind is needed.
pub(crate) const KEEP_RESOURCE: &str = "keep-resource";
pub(crate) const UNKEEP_RESOURCE: &str = "unkeep-resource";

/// The evidence `mutation` Add on a source's new members records under [`RESOLVE_UPSTREAM`]:
/// it writes members of a source at its pin, as a resolve does.
pub(crate) const ADD_UPSTREAM_MEMBERS: &str = "add-upstream-members";

/// The evidence `mutation` untagging Resources, renaming a tag and removing a tag record under
/// [`TAG_RESOURCES`]: each is one change to the Library's tags, so no new kind is needed.
pub(crate) const UNTAG_RESOURCES: &str = "untag-resources";
pub(crate) const RENAME_TAG: &str = "rename-tag";
pub(crate) const REMOVE_TAG: &str = "remove-tag";

/// `(kind, evidence)` pairs where a writer's evidence names something other than its kind.
const OTHER_EVIDENCE: [(&str, &str); 12] = [
    (CREATE_RESOURCE, CREATE_HARNESS_INSTRUCTION),
    (INCLUDE_TARGET, EXCLUDE_TARGET),
    (INCLUDE_TARGET, KEEP_RESOURCE),
    (INCLUDE_TARGET, UNKEEP_RESOURCE),
    (APPROVE_FILES, DECLINE_FILES),
    (APPROVE_FILES, ANSWER_NAME_CLASH),
    (STOP_UPSTREAM_UPDATES, SET_UPSTREAM_UPDATES),
    (RESOLVE_UPSTREAM, USE_SOURCE_VERSION),
    (RESOLVE_UPSTREAM, ADD_UPSTREAM_MEMBERS),
    (TAG_RESOURCES, UNTAG_RESOURCES),
    (TAG_RESOURCES, RENAME_TAG),
    (TAG_RESOURCES, REMOVE_TAG),
];

/// Whether an operation's evidence `mutation` belongs to its stored kind.
pub(crate) fn evidence_agrees(kind: &str, evidence: &str) -> bool {
    kind == evidence || OTHER_EVIDENCE.contains(&(kind, evidence))
}
