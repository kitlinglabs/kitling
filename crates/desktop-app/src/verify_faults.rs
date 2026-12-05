//! Read faults a verify scenario injects (`faults` in docs/agent-verification.md).
//!
//! A faulted Library read answers busy, fails, or never answers, so a scenario can put a route
//! into its loading, error, and busy states. A window's change to the Library (`mutate`) can be
//! faulted the same way: refused, or held unanswered so its expected result stays on screen.
//! Compiled only for tests and the `verify` runner, never into a release build.
//!
//! The verify mount installs [`VerifyFaults`] from the scenario before the frame's window opens.
//! The supervisor's direct reads (`supervisor::proposals::execute_direct`) consult it, and so do
//! the Resource page and detail, Prompt, and Context reads its lanes run for the query store
//! (`supervisor::controller::query_admission`), a version's files, the Library refresh and a
//! window's change its lanes run (`supervisor::controller::fault_work`), and the catalog
//! refresh (`crate::catalog::CatalogService::refresh`).

use crate::library_queries::LibraryQueryKey;
use engine::commands::OperationKind;
use engine::errors::{FailureClass, RequestError};
use gpui::{App, Global};
use runtime::errors::{CommandFailure, SupervisorError};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, PoisonError};

/// One read fault, as a scenario lists it:
/// `{"read":"read_usage_overview","answer":"busy","times":2}`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct ReadFault {
    /// The read it applies to.
    pub read: ReadName,
    /// What the read answers instead.
    pub answer: FaultAnswer,
    /// How many matching reads answer [`Self::answer`]; every one when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub times: Option<u32>,
    /// How many matching reads answer normally before the fault starts.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub after: u32,
    /// Only re-reads match: reads of a query that already holds rows (a Resource, Prompt,
    /// Context, or note list with at least one entry, or a detail already read). A re-read
    /// after a change can then fail however many reads opening the route took. Only the reads
    /// the query store runs have rows; a direct read never matches.
    #[serde(default, skip_serializing_if = "is_false")]
    pub after_rows: bool,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
const fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl ReadFault {
    /// Every `read` answers `answer`.
    #[must_use]
    pub const fn new(read: OperationKind, answer: FaultAnswer) -> Self {
        Self {
            read: ReadName(Read::Command(read)),
            answer,
            times: None,
            after: 0,
            after_rows: false,
        }
    }

    /// Every Prompt or Context `read` answers `answer`.
    #[must_use]
    pub const fn content(read: ContentRead, answer: FaultAnswer) -> Self {
        Self {
            read: ReadName(Read::Content(read)),
            answer,
            times: None,
            after: 0,
            after_rows: false,
        }
    }

    /// Every refresh of the Kitling catalog answers `answer`.
    #[must_use]
    pub const fn catalog(answer: FaultAnswer) -> Self {
        Self {
            read: ReadName(Read::CatalogRefresh),
            answer,
            times: None,
            after: 0,
            after_rows: false,
        }
    }

    /// Every draft of the Add eval sheet answers `answer`.
    #[must_use]
    pub const fn draft_eval(answer: FaultAnswer) -> Self {
        Self {
            read: ReadName(Read::DraftEval),
            answer,
            times: None,
            after: 0,
            after_rows: false,
        }
    }

    /// Only `times` matching reads answer the fault; later ones answer normally.
    #[must_use]
    pub const fn times(mut self, times: u32) -> Self {
        self.times = Some(times);
        self
    }

    /// The first `after` matching reads answer normally.
    #[must_use]
    pub const fn after(mut self, after: u32) -> Self {
        self.after = after;
        self
    }

    /// Only re-reads of a query that already holds rows match (the `after_rows` field).
    #[must_use]
    pub const fn after_rows(mut self) -> Self {
        self.after_rows = true;
        self
    }

    /// Whether the read with this zero-based `index` among the matching ones is faulted.
    fn applies_to(&self, index: u32) -> bool {
        index >= self.after && self.times.is_none_or(|times| index - self.after < times)
    }
}

/// What a faulted read answers.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FaultAnswer {
    /// The Library is busy ([`FailureClass::Busy`]), as when admission is full.
    Busy,
    /// The read fails ([`FailureClass::Storage`]).
    Fail,
    /// The read never answers.
    Hold,
}

impl FaultAnswer {
    /// The failure the read answers; for [`Self::Hold`], a future that never completes. It
    /// parks without a wake, so it leaves nothing runnable and the frame still settles.
    pub(crate) async fn failure(self) -> CommandFailure {
        let (class, detail) = match self {
            Self::Busy => (FailureClass::Busy, "busy (a verify fault)"),
            Self::Fail => (FailureClass::Storage, "failed (a verify fault)"),
            Self::Hold => return std::future::pending().await,
        };
        CommandFailure {
            class,
            detail: detail.to_owned(),
        }
    }

    /// The error a faulted query read settles with, or `None` for [`Self::Hold`], whose read
    /// never settles.
    pub(crate) fn query_error(self) -> Option<SupervisorError> {
        self.request_error().map(SupervisorError::from)
    }

    /// The error a faulted read that answers through its own reply, or a faulted refresh,
    /// answers; `None` for [`Self::Hold`].
    pub(crate) fn request_error(self) -> Option<RequestError> {
        Some(match self {
            Self::Busy => RequestError::Busy {
                reason: "busy (a verify fault)".to_owned(),
            },
            Self::Fail => RequestError::Storage {
                detail: "failed (a verify fault)".to_owned(),
            },
            Self::Hold => return None,
        })
    }

    /// What a faulted change to the Library is refused with; `None` for [`Self::Hold`], which
    /// leaves it unanswered.
    pub(crate) const fn mutation_failure(self) -> Option<&'static str> {
        match self {
            Self::Busy => Some("busy (a verify fault)"),
            Self::Fail => Some("failed (a verify fault)"),
            Self::Hold => None,
        }
    }
}

/// A Prompt or Context read, which the query store runs on its lanes rather than as a Library
/// command, named for the command that serves it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentRead {
    /// A page of the Prompt list: `read_prompt_page`.
    PromptPage,
    /// One Prompt: `read_prompt`.
    Prompt,
    /// A page of the Context list: `read_context_collections`.
    ContextCollections,
    /// A page of one Context's notes: `read_context_documents`.
    ContextDocuments,
    /// One Context with its notes and files: `read_context_collection`.
    ContextCollection,
    /// One note: `read_context_document`.
    ContextDocument,
    /// One Context rendered for loading: `render_context`.
    RenderContext,
}

impl ContentRead {
    const NAMES: [(Self, &'static str); 7] = [
        (Self::PromptPage, "read_prompt_page"),
        (Self::Prompt, "read_prompt"),
        (Self::ContextCollections, "read_context_collections"),
        (Self::ContextDocuments, "read_context_documents"),
        (Self::ContextCollection, "read_context_collection"),
        (Self::ContextDocument, "read_context_document"),
        (Self::RenderContext, "render_context"),
    ];

    /// The read that answers `key`, when it is a Prompt or Context read.
    pub(crate) const fn for_key(key: &LibraryQueryKey) -> Option<Self> {
        Some(match key {
            LibraryQueryKey::PromptCollection { .. } => Self::PromptPage,
            LibraryQueryKey::PromptDetail(_) => Self::Prompt,
            LibraryQueryKey::ContextCollection { .. } => Self::ContextCollections,
            LibraryQueryKey::ContextDocumentCollection { .. } => Self::ContextDocuments,
            LibraryQueryKey::ContextCollectionDetail(_) => Self::ContextCollection,
            LibraryQueryKey::ContextDocument(_) => Self::ContextDocument,
            LibraryQueryKey::ContextRendered(_) => Self::RenderContext,
            LibraryQueryKey::Status
            | LibraryQueryKey::ResourceCollection(_)
            | LibraryQueryKey::ResourceDetail(_)
            | LibraryQueryKey::Sources
            | LibraryQueryKey::HarnessPlugins
            | LibraryQueryKey::LibrarySkills => return None,
        })
    }

    fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(read, _)| *read == self)
            .map_or("", |(_, name)| name)
    }
}

/// The catalog refresh's name: Discover fetching newer picks from the Kitling host.
const CATALOG_REFRESH: &str = "refresh_catalog";

/// The Add eval sheet's draft's name: Claude Code drafting cases from a description.
const DRAFT_EVAL: &str = "draft_eval";

/// A read a fault can name: a Library command, a Prompt or Context read, or the catalog
/// refresh.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Read {
    Command(OperationKind),
    Content(ContentRead),
    /// Discover's fetch of newer picks: `refresh_catalog`. It never reaches the Library, and
    /// any fault answer fails it as a host that answered with an error does.
    CatalogRefresh,
    /// The Add eval sheet's draft: `draft_eval`. The sandbox never runs Claude Code; a faulted
    /// draft fails, or with `hold` never answers, instead of answering the sandbox's cases.
    DraftEval,
}

impl Read {
    /// The read that answers `key`: a Resource page or detail is the Library command that reads
    /// it (`read_resource_page`, `read_resource`), a Prompt or Context read its own name.
    pub(crate) const fn for_key(key: &LibraryQueryKey) -> Option<Self> {
        match key {
            LibraryQueryKey::ResourceCollection(_) => {
                Some(Self::Command(OperationKind::ReadResourcePage))
            }
            LibraryQueryKey::ResourceDetail(_) => Some(Self::Command(OperationKind::ReadResource)),
            _ => match ContentRead::for_key(key) {
                Some(read) => Some(Self::Content(read)),
                None => None,
            },
        }
    }
}

impl From<OperationKind> for Read {
    fn from(kind: OperationKind) -> Self {
        Self::Command(kind)
    }
}

impl From<ContentRead> for Read {
    fn from(read: ContentRead) -> Self {
        Self::Content(read)
    }
}

/// A read by name, which any other name is rejected for when the scenario is read.
///
/// The name is a Library command kind in `snake_case`, such as `read_usage_overview` for
/// [`OperationKind::ReadUsageOverview`], a [`ContentRead`]'s name, such as
/// `read_prompt_page`, `refresh_catalog`, or `draft_eval`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ReadName(Read);

/// Why a string is not a [`ReadName`].
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error(
    "unknown read {0:?}; a read is a Library command kind in snake_case, such as \
     `read_usage_overview`, a Prompt or Context read, such as `read_prompt_page`, \
     `refresh_catalog`, or `draft_eval`"
)]
pub struct UnknownRead(String);

impl TryFrom<String> for ReadName {
    type Error = UnknownRead;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let command = OperationKind::ALL
            .iter()
            .find(|kind| snake_name(**kind) == value)
            .map(|kind| Read::Command(*kind));
        let content = || {
            ContentRead::NAMES
                .iter()
                .find(|(_, name)| *name == value)
                .map(|(read, _)| Read::Content(*read))
        };
        let catalog = || (value == CATALOG_REFRESH).then_some(Read::CatalogRefresh);
        let draft = || (value == DRAFT_EVAL).then_some(Read::DraftEval);
        command
            .or_else(content)
            .or_else(catalog)
            .or_else(draft)
            .map(Self)
            .ok_or(UnknownRead(value))
    }
}

impl From<ReadName> for String {
    fn from(name: ReadName) -> Self {
        match name.0 {
            Read::Command(kind) => snake_name(kind),
            Read::Content(read) => read.name().to_owned(),
            Read::CatalogRefresh => CATALOG_REFRESH.to_owned(),
            Read::DraftEval => DRAFT_EVAL.to_owned(),
        }
    }
}

/// `kind`'s name in `snake_case`: `ReadUsageOverview` is `read_usage_overview`.
fn snake_name(kind: OperationKind) -> String {
    let mut name = String::new();
    for character in format!("{kind:?}").chars() {
        if character.is_ascii_uppercase() && !name.is_empty() {
            name.push('_');
        }
        name.push(character.to_ascii_lowercase());
    }
    name
}

/// The read faults of the frame being verified, with how many matching reads each has seen.
/// Cloning shares the counts, so a read running off the foreground counts against the same
/// faults.
#[derive(Clone, Debug, Default)]
pub struct VerifyFaults(Arc<Mutex<Vec<(ReadFault, u32)>>>);

impl Global for VerifyFaults {}

impl VerifyFaults {
    /// Installs `faults` for the frame about to open, replacing an earlier frame's, with every
    /// count at zero.
    pub fn install(cx: &mut App, faults: &[ReadFault]) {
        let armed = faults.iter().map(|fault| (fault.clone(), 0)).collect();
        cx.set_global(Self(Arc::new(Mutex::new(armed))));
    }

    /// The installed faults, for a read about to run off the foreground.
    pub(crate) fn current(cx: &App) -> Option<Self> {
        cx.try_global::<Self>().cloned()
    }

    /// Counts one `read` against every fault for it and returns the answer of the first fault
    /// that applies to it, or `None` when it answers normally. A read outside the query store
    /// holds no rows, so faults that wait for them (`after_rows`) never match it.
    pub(crate) fn answer(&self, read: impl Into<Read>) -> Option<FaultAnswer> {
        self.answer_query(read, false)
    }

    /// [`Self::answer`] for a read of a query that already holds rows when `holds_rows` is
    /// set: only then do faults with `after_rows` match it.
    pub(crate) fn answer_query(
        &self,
        read: impl Into<Read>,
        holds_rows: bool,
    ) -> Option<FaultAnswer> {
        let read = read.into();
        let mut answer = None;
        for (fault, seen) in self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter_mut()
            .filter(|(fault, _)| fault.read.0 == read && (holds_rows || !fault.after_rows))
        {
            if answer.is_none() && fault.applies_to(*seen) {
                answer = Some(fault.answer);
            }
            *seen += 1;
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_named_by_their_command_kind_in_snake_case() -> Result<(), serde_json::Error> {
        let fault: ReadFault =
            serde_json::from_str(r#"{"read":"read_usage_overview","answer":"busy","times":2}"#)?;
        assert_eq!(
            fault,
            ReadFault::new(OperationKind::ReadUsageOverview, FaultAnswer::Busy).times(2)
        );
        assert_eq!(
            serde_json::to_string(&fault)?,
            r#"{"read":"read_usage_overview","answer":"busy","times":2}"#
        );
        let error = serde_json::from_str::<ReadFault>(r#"{"read":"usage","answer":"fail"}"#)
            .err()
            .map_or_default(|error| error.to_string());
        assert!(error.contains("unknown read \"usage\""), "{error}");
        Ok(())
    }

    #[test]
    fn every_read_has_a_distinct_name_that_reads_back() {
        let reads = OperationKind::ALL
            .iter()
            .map(|kind| Read::Command(*kind))
            .chain(
                ContentRead::NAMES
                    .iter()
                    .map(|(read, _)| Read::Content(*read)),
            )
            .chain([Read::CatalogRefresh]);
        let mut names = std::collections::BTreeSet::new();
        for read in reads {
            let name = String::from(ReadName(read));
            assert!(names.insert(name.clone()), "{name} names two reads");
            assert_eq!(
                ReadName::try_from(name.clone()),
                Ok(ReadName(read)),
                "{name}"
            );
        }
    }

    #[test]
    fn content_reads_are_named_for_their_command() -> Result<(), serde_json::Error> {
        let fault: ReadFault =
            serde_json::from_str(r#"{"read":"read_prompt_page","answer":"fail"}"#)?;
        assert_eq!(
            fault,
            ReadFault::content(ContentRead::PromptPage, FaultAnswer::Fail)
        );
        let key = LibraryQueryKey::ContextCollection {
            query: String::new(),
        };
        assert_eq!(
            ContentRead::for_key(&key),
            Some(ContentRead::ContextCollections)
        );
        assert_eq!(ContentRead::for_key(&LibraryQueryKey::Status), None);
        Ok(())
    }

    #[test]
    fn resource_queries_are_faulted_as_the_commands_that_read_them() {
        let detail = LibraryQueryKey::ResourceDetail(crate::test_id("review"));
        assert_eq!(
            Read::for_key(&detail),
            Some(Read::Command(OperationKind::ReadResource))
        );
        let prompts = LibraryQueryKey::PromptCollection {
            query: String::new(),
        };
        assert_eq!(
            Read::for_key(&prompts),
            Some(Read::Content(ContentRead::PromptPage))
        );
        assert_eq!(Read::for_key(&LibraryQueryKey::Status), None);
    }

    #[test]
    fn after_and_times_pick_which_matching_reads_are_faulted() {
        let usage = OperationKind::ReadUsageOverview;
        let cases = [
            (
                ReadFault::new(usage, FaultAnswer::Busy).times(2),
                [true, true, false, false],
            ),
            (
                ReadFault::new(usage, FaultAnswer::Busy).after(1),
                [false, true, true, true],
            ),
            (
                ReadFault::new(usage, FaultAnswer::Busy).after(1).times(1),
                [false, true, false, false],
            ),
            (
                ReadFault::new(usage, FaultAnswer::Busy),
                [true, true, true, true],
            ),
        ];
        for (fault, expected) in cases {
            let faults = VerifyFaults(Arc::new(Mutex::new(vec![(fault.clone(), 0)])));
            // A read of another kind neither answers the fault nor counts against it.
            assert_eq!(faults.answer(OperationKind::ReadProjectTrust), None);
            let answered = expected.map(|_| faults.answer(usage).is_some());
            assert_eq!(answered, expected, "{fault:?}");
        }
    }

    #[test]
    fn after_rows_counts_only_reads_of_a_query_that_holds_rows() -> Result<(), serde_json::Error> {
        let fault: ReadFault = serde_json::from_str(
            r#"{"read":"read_prompt_page","answer":"fail","after_rows":true,"times":1}"#,
        )?;
        assert_eq!(
            fault,
            ReadFault::content(ContentRead::PromptPage, FaultAnswer::Fail)
                .after_rows()
                .times(1)
        );
        let faults = VerifyFaults(Arc::new(Mutex::new(vec![(fault, 0)])));
        // Opening reads find no rows, however many there are: none is faulted or counted.
        for _ in 0..3 {
            assert_eq!(faults.answer_query(ContentRead::PromptPage, false), None);
        }
        assert_eq!(faults.answer(ContentRead::PromptPage), None);
        // The first re-read fails; `times` counts re-reads only.
        assert_eq!(
            faults.answer_query(ContentRead::PromptPage, true),
            Some(FaultAnswer::Fail)
        );
        assert_eq!(faults.answer_query(ContentRead::PromptPage, true), None);
        Ok(())
    }

    #[test]
    fn the_catalog_refresh_has_a_name_of_its_own() -> Result<(), serde_json::Error> {
        let fault: ReadFault =
            serde_json::from_str(r#"{"read":"refresh_catalog","answer":"fail"}"#)?;
        assert_eq!(fault, ReadFault::catalog(FaultAnswer::Fail));
        assert_eq!(
            serde_json::to_string(&fault)?,
            r#"{"read":"refresh_catalog","answer":"fail"}"#
        );
        Ok(())
    }

    #[test]
    fn faults_on_one_read_count_together_and_the_first_that_applies_answers() {
        let usage = OperationKind::ReadUsageOverview;
        let faults = VerifyFaults(Arc::new(Mutex::new(vec![
            (ReadFault::new(usage, FaultAnswer::Busy).times(2), 0),
            (ReadFault::new(usage, FaultAnswer::Fail).after(2), 0),
        ])));
        let answers = [(); 3].map(|()| faults.answer(usage));
        assert_eq!(
            answers,
            [
                Some(FaultAnswer::Busy),
                Some(FaultAnswer::Busy),
                Some(FaultAnswer::Fail)
            ]
        );
    }
}
