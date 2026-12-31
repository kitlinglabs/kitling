//! The operation ledger kinds and evidence tags this build writes.
//!
//! `operations.kind` has no `CHECK`, so adding a kind needs no schema change.

macro_rules! operation_kinds {
    (
        kinds {
            $($kind_name:ident = $kind_wire:literal,)*
        }
        evidence {
            $(
                $(#[$ev_meta:meta])*
                $ev_vis:vis $ev_name:ident = $ev_wire:literal => $parent_kind:ident,
            )*
        }
    ) => {
        $(pub(crate) const $kind_name: &str = $kind_wire;)*

        $(
            $(#[$ev_meta])*
            $ev_vis const $ev_name: &str = $ev_wire;
        )*

        pub(crate) const WRITTEN: &[&str] = &[$($kind_name),*];

        const OTHER_EVIDENCE: &[(&str, &str)] = &[
            $(($parent_kind, $ev_name),)*
        ];
    };
}

operation_kinds! {
    kinds {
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
    evidence {
        pub(crate) CREATE_HARNESS_INSTRUCTION = "create-harness-instruction" => CREATE_RESOURCE,
        pub(crate) SAVE_EVAL_SUITE = "save-eval-suite" => UPDATE_RESOURCE,
        pub(crate) USE_HARNESS_COPY = "use-harness-copy" => UPDATE_RESOURCE,
        pub(crate) REPLACE_WITH_FOLDER = "replace-with-folder" => IMPORT_FOLDER,
        pub(crate) EXCLUDE_TARGET = "exclude-target" => INCLUDE_TARGET,
        /// Remove link and Replace link with Kitling's copy: a delivery choice for one Target.
        pub(crate) REMOVE_LINK = "remove-link" => INCLUDE_TARGET,
        /// Moves copies in harness folders to the Trash, unlike the Library-only [`TURN_OFF`].
        pub(crate) TRASH_OFF_COPIES = "trash-off-copies" => TURN_OFF,
        pub(crate) KEEP_RESOURCE = "keep-resource" => INCLUDE_TARGET,
        pub(crate) UNKEEP_RESOURCE = "unkeep-resource" => INCLUDE_TARGET,
        /// The evidence `mutation` Don't allow (files declined) records under [`APPROVE_FILES`]:
        /// both answer the same questions, so no new kind is needed.
        pub(crate) DECLINE_FILES = "decline-files" => APPROVE_FILES,
        pub(crate) ALLOW_REQUESTED_PERMISSIONS = "allow-requested-permissions" => APPROVE_FILES,
        /// Legacy evidence tag still recognized when inspecting older ledgers.
        ANSWER_NAME_CLASH = "answer-name-clash" => APPROVE_FILES,
        pub(crate) SET_UPSTREAM_UPDATES = "set-upstream-updates" => STOP_UPSTREAM_UPDATES,
        pub(crate) USE_SOURCE_VERSION = "use-source-version" => RESOLVE_UPSTREAM,
        pub(crate) ADD_UPSTREAM_MEMBERS = "add-upstream-members" => RESOLVE_UPSTREAM,
        pub(crate) UNTAG_RESOURCES = "untag-resources" => TAG_RESOURCES,
        pub(crate) RENAME_TAG = "rename-tag" => TAG_RESOURCES,
        pub(crate) REMOVE_TAG = "remove-tag" => TAG_RESOURCES,
    }
}

/// The kinds, and the evidence tags of a kind, whose change also writes harness folders.
const HARNESS_WRITING: &[&str] = &[
    INSTALL,
    INSTALL_LINKED_GROUP,
    REMOVE_AVAILABILITY,
    DELETE_RESOURCE,
    REMOVE_PROJECT,
    REMOVE_LINK,
    TRASH_OFF_COPIES,
];

/// Whether an interrupted operation can have left nothing half done in a harness: it changes
/// only the Library, whose own transactions are there whole or not at all. A resolution counts,
/// since the operation it resolves still waits on its own. A kind this build does not know does
/// not.
pub(crate) fn changes_only_the_library(kind: &str, evidence: Option<&str>) -> bool {
    WRITTEN.contains(&kind)
        && !HARNESS_WRITING.contains(&kind)
        && evidence.is_none_or(|evidence| !HARNESS_WRITING.contains(&evidence))
}

pub(crate) fn evidence_agrees(kind: &str, evidence: &str) -> bool {
    kind == evidence || OTHER_EVIDENCE.contains(&(kind, evidence))
}
