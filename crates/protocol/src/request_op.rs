//! What each request is, as a value, and which Kitling surface sends it.
//!
//! [`Request::op`] names a request without its fields (the wire's `op` tag), and
//! [`RequestOp::exposure`] records which surface is meant to send it. Both matches are
//! exhaustive, so a new request cannot compile until it is placed, and the MCP tests check that
//! the tools send exactly the ops exposed to MCP.

use crate::request::Request;

/// Which Kitling surface sends a request op.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Exposure {
    /// A `kitling mcp` tool sends it; the `kitling` command line may too.
    Mcp,
    /// Only the `kitling` command line sends it.
    Cli,
    /// Only the Kitling app sends it, such as a trust approval opened from a link.
    App,
    /// No Kitling surface sends it.
    Unsent,
}

macro_rules! request_ops {
    ($($op:ident),* $(,)?) => {
        /// A [`Request`] variant without its fields: the wire's `op` tag.
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub enum RequestOp {
            $($op,)*
        }

        impl RequestOp {
            /// Every op, in declaration order.
            pub const ALL: &[Self] = &[$(Self::$op,)*];
        }

        impl Request {
            /// The op this request performs.
            #[must_use]
            pub const fn op(&self) -> RequestOp {
                match self {
                    $(Self::$op { .. } => RequestOp::$op,)*
                }
            }
        }
    };
}

request_ops! {
    Status,
    ResourceList,
    ResourceGet,
    ResourceCreate,
    ResourceUpdate,
    ResourcePublish,
    ResourceHistory,
    ResourceDelete,
    ResourceTurnOff,
    ResourceTurnOn,
    ResourcePropose,
    ProposalList,
    InstallPlan,
    InstallApply,
    InstallApplyPlan,
    Uninstall,
    PromptList,
    PromptSearch,
    PromptGet,
    PromptCreate,
    PromptUpdate,
    PromptDelete,
    ContextList,
    ContextSearch,
    ContextGet,
    ContextRender,
    ContextCreate,
    ContextUpdate,
    ContextDelete,
    ContextDocumentList,
    ContextDocumentGet,
    ContextDocumentCreate,
    ContextDocumentUpdate,
    ContextDocumentDelete,
    ContextSave,
    ContextPropose,
    PromptPropose,
    ProposalDismiss,
    ContextFileAdd,
    ContextFileRemove,
    ContextFileRefresh,
    ProjectAdd,
    LibraryExport,
    LibraryImport,
    Import,
    InstallPreview,
    FileApprove,
    SourcePropose,
    SourceList,
    SourceStatus,
    SourcePreview,
    SourceCheck,
    EvalPlan,
    EvalStart,
    EvalStatus,
    EvalCancel,
    EvalResults,
    EvalTrial,
    EvalSuiteGet,
    EvalSuiteSave,
    EvalCasesDraft,
}

impl RequestOp {
    /// Which surface is meant to send this op.
    #[must_use]
    pub const fn exposure(self) -> Exposure {
        match self {
            Self::Status
            | Self::ResourceList
            | Self::ResourceGet
            | Self::ResourceCreate
            | Self::ResourceUpdate
            | Self::ResourcePublish
            | Self::ResourceDelete
            | Self::ResourceTurnOff
            | Self::ResourceTurnOn
            | Self::InstallApply
            | Self::InstallApplyPlan
            | Self::PromptList
            | Self::PromptGet
            | Self::PromptCreate
            | Self::PromptUpdate
            | Self::PromptDelete
            | Self::ContextList
            | Self::ContextGet
            | Self::ContextRender
            | Self::ContextDelete
            | Self::ContextDocumentGet
            | Self::ContextSave
            | Self::ProjectAdd
            | Self::Import
            | Self::EvalPlan
            | Self::EvalStart
            | Self::EvalStatus
            | Self::EvalCancel
            | Self::EvalResults
            | Self::EvalTrial
            | Self::EvalSuiteGet
            | Self::EvalSuiteSave
            | Self::EvalCasesDraft => Exposure::Mcp,
            Self::ResourceHistory
            | Self::ResourcePropose
            | Self::ProposalList
            | Self::InstallPlan
            | Self::Uninstall
            | Self::ContextCreate
            | Self::ContextUpdate
            | Self::ContextDocumentList
            | Self::ContextDocumentCreate
            | Self::ContextDocumentUpdate
            | Self::ContextDocumentDelete
            | Self::ContextFileAdd
            | Self::ContextFileRemove
            | Self::ContextFileRefresh
            | Self::LibraryExport
            | Self::LibraryImport
            | Self::InstallPreview
            | Self::SourcePropose
            | Self::SourceList
            | Self::SourcePreview
            | Self::SourceCheck => Exposure::Cli,
            // Trust approvals open from a link the command line prints; only the app grants
            // them.
            Self::FileApprove => Exposure::App,
            Self::PromptSearch
            | Self::ContextSearch
            | Self::PromptPropose
            | Self::ContextPropose
            | Self::ProposalDismiss
            | Self::SourceStatus => Exposure::Unsent,
        }
    }
}
