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
    LibraryStatus,
    ResourceList,
    ResourceGet,
    ResourceCreate,
    ResourceUpdate,
    ResourcePublish,
    ResourceRestore,
    ResourceHistory,
    ResourceDeletePreview,
    ResourceDelete,
    ResourceTurnOff,
    ResourceTurnOn,
    ResourcePropose,
    ProposalList,
    ResourceDeliveryPreview,
    ResourceDeliver,
    ResourceDeliveryRemovePreview,
    ResourceDeliveryRemove,
    PromptList,
    PromptGet,
    PromptCreate,
    PromptUpdate,
    PromptDelete,
    ContextList,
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
    ContextFileAdd,
    ContextFileRemove,
    ContextFileRefresh,
    ProjectAdd,
    LibraryExport,
    LibraryImport,
    ResourceImport,
    ResourceImportPreview,
    ResourceFilesApprove,
    SourcePropose,
    SourceList,
    SourcePreview,
    SourceUpdateCheck,
    EvalPlan,
    EvalStart,
    EvalStatus,
    EvalCancel,
    EvalResultsGet,
    EvalTrialGet,
    EvalSuiteGet,
    EvalSuiteSave,
    EvalCasesDraft,
}

impl RequestOp {
    /// Which surface is meant to send this op.
    #[must_use]
    pub const fn exposure(self) -> Exposure {
        match self {
            Self::LibraryStatus
            | Self::ResourceList
            | Self::ResourceGet
            | Self::ResourceCreate
            | Self::ResourceUpdate
            | Self::ResourcePublish
            | Self::ResourceRestore
            | Self::ResourceHistory
            | Self::ResourceDeletePreview
            | Self::ResourceDelete
            | Self::ResourceTurnOff
            | Self::ResourceTurnOn
            | Self::ResourceDeliveryPreview
            | Self::ResourceDeliver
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
            | Self::ResourceImport
            | Self::EvalPlan
            | Self::EvalStart
            | Self::EvalStatus
            | Self::EvalCancel
            | Self::EvalResultsGet
            | Self::EvalTrialGet
            | Self::EvalSuiteGet
            | Self::EvalSuiteSave
            | Self::EvalCasesDraft => Exposure::Mcp,
            Self::ResourcePropose
            | Self::ProposalList
            | Self::ResourceDeliveryRemovePreview
            | Self::ResourceDeliveryRemove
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
            | Self::ResourceImportPreview
            | Self::SourcePropose
            | Self::SourceList
            | Self::SourcePreview
            | Self::SourceUpdateCheck => Exposure::Cli,
            // Trust approvals open from a link the command line prints; only the app grants
            // them.
            Self::ResourceFilesApprove => Exposure::App,
        }
    }
}
