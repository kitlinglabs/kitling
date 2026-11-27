//! The Install sheet's state (design spec S2), for the trust decisions that still open a sheet:
//! importing a skill folder, and a command-line trust request (S2c), which reopens an install or
//! the review of a Resource's waiting files bound to what the command line asked for. Every
//! other install is one click.
//!
//! The sheet's view observes this entity; the session controller drives it and owns the reads
//! and the mutation. No access is preselected (a command-line request's own answers excepted,
//! shown for review): the primary action stays disabled until every question of every file is
//! answered, and it is never optimistic. Nothing is ever left out for what it contains.

use desktop_app::catalog::ReadFailure;
use domain::{
    identifiers::{BundleDigest, ResourceId},
    trust::FileApproval,
};
use engine::install_preview::{
    ApprovalReview, InstallDecision, InstallPreview, InstallRefusal, ReviewedInstall,
};
use gpui::Context;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// One answer to one question about a file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InstallAnswer {
    Allow,
    DontAllow,
}

/// Whether `path` names a zip: a shared skill the Install sheet opens
/// ([`SheetSource::Archive`]).
pub(crate) fn is_zip(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

/// What the sheet reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SheetSource {
    /// A skill folder to install.
    Folder(String),
    /// A shared skill (`.zip`) to install: unpacked into a private folder first, then read as
    /// one ([`InstallSheet::hold_archive`]).
    Archive { path: String },
    /// A Resource whose files wait for approval.
    Resource(ResourceId),
}

/// What the sheet shows once read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SheetSubject {
    Install(Box<InstallPreview>),
    Approve(Box<ApprovalReview>),
}

impl SheetSubject {
    /// One row per file that needs decisions.
    pub(crate) fn decisions(&self) -> &[InstallDecision] {
        match self {
            Self::Install(preview) => &preview.decisions,
            Self::Approve(review) => &review.decisions,
        }
    }

    /// The install preview, for an install of a folder.
    pub(crate) fn install_preview(&self) -> Option<&InstallPreview> {
        match self {
            Self::Install(preview) => Some(preview),
            Self::Approve(_) => None,
        }
    }

    const fn digest(&self) -> &BundleDigest {
        match self {
            Self::Install(preview) => &preview.bundle_digest,
            Self::Approve(review) => &review.bundle_digest,
        }
    }
}

/// A command-line trust request the sheet answers, with what it asked for.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TrustRequestRef {
    /// The `trust` proposal's id; the grant consumes it.
    pub(crate) id: String,
    /// The digest the command line reviewed; the grant binds to it.
    pub(crate) digest: Option<BundleDigest>,
    /// The command line's answers, shown for review.
    pub(crate) allowed: Vec<FileApproval>,
    pub(crate) declined: Vec<FileApproval>,
    /// Targets the command line deselected.
    pub(crate) excluded_target_ids: Vec<String>,
}

/// Where the sheet is in its flow.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum InstallPhase {
    /// Nothing is shown.
    #[default]
    Closed,
    Loading(SheetSource),
    /// The source could not be read (offline, or another failure); Retry reads it again.
    Failed {
        source: SheetSource,
        failure: ReadFailure,
    },
    /// The source itself holds nothing to install, or breaks a bundle rule. No retry.
    Refused {
        source: SheetSource,
        refusal: InstallRefusal,
    },
    /// Read and shown, with what the last confirm (or the read after a conflict) left to say.
    Ready {
        subject: SheetSubject,
        outcome: ConfirmOutcome,
    },
    /// The decision was submitted and has not answered.
    Busy(SheetSubject),
}

/// What a shown sheet says about its last confirm. One at a time: each new confirm clears it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ConfirmOutcome {
    /// Nothing to say: not confirmed yet.
    #[default]
    Clean,
    /// The decision changed nothing; Retry may succeed.
    Failed,
    /// Refused for a reason no retry changes; the line says why, without Retry.
    Refused(&'static str),
    /// The source changed since it was shown, and was read again.
    SourceChanged,
}

impl ConfirmOutcome {
    /// Whether the failure line shows (with Retry unless refused).
    pub(crate) const fn failed(self) -> bool {
        matches!(self, Self::Failed | Self::Refused(_))
    }
}

/// The answer to "You already have a skill named …": neither is preselected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClashAnswer {
    /// Install as a new skill under the next free name (`code-review-2`).
    KeepBoth,
    /// A new version of the Library's skill, which Undo takes back.
    ReplaceYours,
}

/// What a taken name asks of the sheet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NameClash {
    /// The Library's skill of this name holds these very files: nothing to install.
    SameFiles,
    /// Another skill has the name: Keep both, or Replace yours when `replaceable`.
    Taken { replaceable: bool },
}

impl NameClash {
    /// The clash `preview` shows, if its name is taken.
    pub(crate) fn of(preview: &InstallPreview) -> Option<Self> {
        if !preview.name_taken {
            return None;
        }
        Some(if preview.same_files {
            Self::SameFiles
        } else {
            Self::Taken {
                replaceable: preview.replaceable_id().is_some(),
            }
        })
    }
}

/// One read of the sheet's source. Its answer applies only while it is the sheet's read, so a
/// read stopped by Escape, Retry, or a switch cannot fill the sheet opened after it. It is the
/// read's own cancel flag.
#[derive(Clone, Debug, Default)]
pub(crate) struct ReadToken(Arc<AtomicBool>);

impl ReadToken {
    #[cfg(test)]
    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The sheet's current read, and whether it reads the source again after a conflict.
#[derive(Default)]
struct SheetRead {
    token: ReadToken,
    after_conflict: bool,
}

/// What the sheet's primary action submits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SheetConfirm {
    Install {
        path: String,
        reviewed: ReviewedInstall,
        /// Replace yours: the Library skill that takes these files as its newest version.
        replace: Option<ResourceId>,
    },
    Approve {
        resource_id: ResourceId,
        approvals: Vec<FileApproval>,
        request_id: Option<String>,
    },
}

/// A part of the sheet closed until asked for.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum SheetSection {
    /// Show details.
    Details,
    /// Where it goes, open for changing.
    Targets,
}

/// Where an install lands when the user chose it in the sheet: every project (user scope) or
/// one Project. Unchosen, the install follows the page it was started from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum InstallPlace {
    AllProjects,
    Project(String),
}

impl InstallPlace {
    /// The Project an install into this place targets; `None` for every project.
    pub(crate) fn project_id(&self) -> Option<&str> {
        match self {
            Self::AllProjects => None,
            Self::Project(project_id) => Some(project_id),
        }
    }
}

/// The Install sheet's state entity.
#[derive(Default)]
pub(crate) struct InstallSheet {
    /// The place chosen in this sheet, if the user changed it.
    chosen_place: Option<InstallPlace>,
    phase: InstallPhase,
    answers: BTreeMap<FileApproval, InstallAnswer>,
    /// Targets the user deselected.
    excluded: BTreeSet<String>,
    /// The parts of the sheet opened for a closer look.
    open: BTreeSet<SheetSection>,
    request: Option<TrustRequestRef>,
    /// The read in flight, or the last one; a new one per read.
    read: SheetRead,
    /// The answer to a taken name, once chosen.
    clash: Option<ClashAnswer>,
    /// The zip the sheet shows, unpacked; its folder goes when the sheet lets go of it.
    opened: Option<runtime::opened_archives::OpenedArchive>,
}

impl InstallSheet {
    /// The sheet's current read.
    #[cfg(test)]
    pub(crate) fn read_token(&self) -> ReadToken {
        self.read.token.clone()
    }

    const fn outcome(&self) -> ConfirmOutcome {
        match &self.phase {
            InstallPhase::Ready { outcome, .. } => *outcome,
            _ => ConfirmOutcome::Clean,
        }
    }

    /// The decision in flight ends with `outcome`: the sheet shows it again with its answers.
    fn confirm_ended(&mut self, outcome: ConfirmOutcome, cx: &mut Context<Self>) {
        if let InstallPhase::Busy(subject) = std::mem::take(&mut self.phase) {
            self.phase = InstallPhase::Ready { subject, outcome };
        }
        cx.notify();
    }

    pub(crate) const fn phase(&self) -> &InstallPhase {
        &self.phase
    }

    pub(crate) fn details_open(&self) -> bool {
        self.open.contains(&SheetSection::Details)
    }

    /// Opens `section`, or closes it.
    fn toggle(&mut self, section: SheetSection, cx: &mut Context<Self>) {
        if !self.open.remove(&section) {
            self.open.insert(section);
        }
        cx.notify();
    }

    pub(crate) const fn source_changed(&self) -> bool {
        matches!(self.outcome(), ConfirmOutcome::SourceChanged)
    }

    /// The command-line request the sheet answers, if any.
    pub(crate) const fn request(&self) -> Option<&TrustRequestRef> {
        self.request.as_ref()
    }

    pub(crate) const fn is_shown(&self) -> bool {
        !matches!(self.phase, InstallPhase::Closed)
    }

    /// What the sheet reads, to read it again.
    pub(crate) fn source(&self) -> Option<SheetSource> {
        match &self.phase {
            InstallPhase::Closed | InstallPhase::Refused { .. } => None,
            InstallPhase::Loading(source) | InstallPhase::Failed { source, .. } => {
                Some(source.clone())
            }
            InstallPhase::Ready { subject, .. } | InstallPhase::Busy(subject) => {
                Some(match subject {
                    // An opened zip is read again from the zip.
                    SheetSubject::Install(_) if self.opened.is_some() => SheetSource::Archive {
                        path: self
                            .opened
                            .as_ref()
                            .map(|opened| opened.archive().to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    },
                    // This sheet previews folders, so the address is the folder path.
                    SheetSubject::Install(preview) => SheetSource::Folder(preview.address.clone()),
                    SheetSubject::Approve(review) => {
                        SheetSource::Resource(review.resource_id.clone())
                    }
                })
            }
        }
    }

    pub(crate) fn targets_open(&self) -> bool {
        self.open.contains(&SheetSection::Targets)
    }

    pub(crate) fn toggle_targets(&mut self, cx: &mut Context<Self>) {
        self.toggle(SheetSection::Targets, cx);
    }

    /// The answer to one question.
    pub(crate) fn answer(&self, question: &FileApproval) -> Option<InstallAnswer> {
        self.answers.get(question).copied()
    }

    /// Whether `target_id` will receive the install.
    pub(crate) fn receives(&self, target_id: &str) -> bool {
        !self.excluded.contains(target_id)
    }

    /// Every question to answer.
    pub(crate) fn questions(&self) -> Vec<FileApproval> {
        match &self.phase {
            InstallPhase::Ready { subject, .. } | InstallPhase::Busy(subject) => subject
                .decisions()
                .iter()
                .flat_map(InstallDecision::approvals)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Why the last install was refused, when no retry can succeed (an untrusted Project, a
    /// request's scope).
    pub(crate) const fn confirm_refusal(&self) -> Option<&'static str> {
        match self.outcome() {
            ConfirmOutcome::Refused(line) => Some(line),
            _ => None,
        }
    }

    /// How many questions are still unanswered, a taken name's among them.
    pub(crate) fn unanswered(&self) -> usize {
        let clash =
            matches!(self.name_clash(), Some(NameClash::Taken { .. })) && self.clash.is_none();
        self.questions()
            .iter()
            .filter(|question| !self.answers.contains_key(*question))
            .count()
            + usize::from(clash)
    }

    /// What the shown install's taken name asks, if anything.
    pub(crate) fn name_clash(&self) -> Option<NameClash> {
        match &self.phase {
            InstallPhase::Ready { subject, .. } | InstallPhase::Busy(subject) => {
                subject.install_preview().and_then(NameClash::of)
            }
            _ => None,
        }
    }

    /// The answer to a taken name, once chosen.
    pub(crate) const fn clash_answer(&self) -> Option<ClashAnswer> {
        self.clash
    }

    /// Answers a taken name; Replace yours only when the Library's skill can be replaced.
    pub(crate) fn set_clash_answer(&mut self, answer: ClashAnswer, cx: &mut Context<Self>) {
        let Some(NameClash::Taken { replaceable }) = self.name_clash() else {
            return;
        };
        if matches!(self.phase, InstallPhase::Ready { .. })
            && (replaceable || answer == ClashAnswer::KeepBoth)
        {
            self.clash = Some(answer);
            cx.notify();
        }
    }

    /// The name of the skill the sheet installs, while it is shown or installing.
    pub(crate) fn name_of_install(&self) -> Option<String> {
        match &self.phase {
            InstallPhase::Ready { subject, .. } | InstallPhase::Busy(subject) => subject
                .install_preview()
                .map(|preview| preview.name.clone()),
            _ => None,
        }
    }

    /// The zip the sheet shows, if it shows one: its file name, for "From Code Review.zip".
    pub(crate) fn archive_name(&self) -> Option<String> {
        self.opened.as_ref().map(|opened| {
            opened
                .archive()
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
        })
    }

    /// Holds the zip `read` unpacked, while `read` is still the sheet's read of it: the sheet
    /// then reads its folder. Returns whether it was held; an unheld one is removed at once.
    pub(crate) fn hold_archive(
        &mut self,
        read: &ReadToken,
        opened: runtime::opened_archives::OpenedArchive,
    ) -> bool {
        if !self.read.token.is(read) || !matches!(self.phase, InstallPhase::Loading(_)) {
            return false;
        }
        self.opened = Some(opened);
        true
    }

    /// Whether the files changed since the command line reviewed them.
    pub(crate) fn request_is_stale(&self) -> bool {
        let Some(digest) = self
            .request
            .as_ref()
            .and_then(|request| request.digest.as_ref())
        else {
            return false;
        };
        matches!(&self.phase, InstallPhase::Ready { subject, .. } if subject.digest() != digest)
    }

    /// Whether the primary action is enabled: a read subject with something to decide, every
    /// question answered, and (for a request) the same files the command line reviewed.
    pub(crate) fn can_confirm(&self) -> bool {
        let InstallPhase::Ready { subject, .. } = &self.phase else {
            return false;
        };
        let has_something = match subject {
            SheetSubject::Install(preview) => NameClash::of(preview) != Some(NameClash::SameFiles),
            SheetSubject::Approve(review) => !review.decisions.is_empty(),
        };
        has_something && self.unanswered() == 0 && !self.request_is_stale()
    }

    /// Starts reading `source`, stopping the read before it. A command-line request brings
    /// its own answers, shown again. The token names this read to its answer.
    /// The place the user chose in this sheet, if any.
    pub(crate) const fn chosen_place(&self) -> Option<&InstallPlace> {
        self.chosen_place.as_ref()
    }

    /// Installs into `place`; the caller reads the source again for it.
    pub(crate) fn choose_place(&mut self, place: InstallPlace) {
        self.chosen_place = Some(place);
    }

    /// A new sheet follows the page it opens from until the user chooses otherwise.
    pub(crate) fn forget_place(&mut self) {
        self.chosen_place = None;
    }

    pub(crate) fn begin_loading(
        &mut self,
        source: SheetSource,
        request: Option<TrustRequestRef>,
        cx: &mut Context<Self>,
    ) -> ReadToken {
        self.answers.clear();
        self.excluded.clear();
        if let Some(request) = &request {
            for approval in &request.allowed {
                self.answers.insert(approval.clone(), InstallAnswer::Allow);
            }
            for approval in &request.declined {
                self.answers
                    .insert(approval.clone(), InstallAnswer::DontAllow);
            }
            self.excluded
                .extend(request.excluded_target_ids.iter().cloned());
        }
        self.request = request;
        self.phase = InstallPhase::Loading(source);
        self.open.clear();
        self.read.token.cancel();
        // A Retry after a read that followed a conflict still says the source changed.
        self.read = SheetRead {
            token: ReadToken::default(),
            after_conflict: self.read.after_conflict,
        };
        cx.notify();
        self.read.token.clone()
    }

    /// Shows `subject`, already read.
    #[cfg(test)]
    pub(crate) fn show(&mut self, subject: SheetSubject, cx: &mut Context<Self>) {
        self.clash = None;
        self.answers.clear();
        self.excluded.clear();
        self.request = None;
        self.open.clear();
        self.read.token.cancel();
        self.read = SheetRead::default();
        self.phase = InstallPhase::Ready {
            subject,
            outcome: ConfirmOutcome::Clean,
        };
        cx.notify();
    }

    /// Accepts the answer of `read`, the sheet's read in flight; any other read's answer
    /// changes nothing.
    pub(crate) fn receive(
        &mut self,
        read: &ReadToken,
        result: Result<Result<SheetSubject, InstallRefusal>, ReadFailure>,
        cx: &mut Context<Self>,
    ) {
        let InstallPhase::Loading(source) = &self.phase else {
            return;
        };
        if !self.read.token.is(read) {
            return;
        }
        let source = source.clone();
        self.phase = match result {
            Ok(Ok(subject)) => {
                let questions = subject
                    .decisions()
                    .iter()
                    .flat_map(InstallDecision::approvals)
                    .collect::<BTreeSet<_>>();
                self.answers
                    .retain(|question, _| questions.contains(question));
                if !matches!(
                    subject.install_preview().and_then(NameClash::of),
                    Some(NameClash::Taken { replaceable })
                        if replaceable || self.clash == Some(ClashAnswer::KeepBoth)
                ) {
                    self.clash = None;
                }
                InstallPhase::Ready {
                    subject,
                    outcome: if self.read.after_conflict {
                        ConfirmOutcome::SourceChanged
                    } else {
                        ConfirmOutcome::Clean
                    },
                }
            }
            Ok(Err(refusal)) => InstallPhase::Refused { source, refusal },
            Err(failure) => InstallPhase::Failed { source, failure },
        };
        cx.notify();
    }

    /// Answers one question.
    pub(crate) fn set_answer(
        &mut self,
        question: FileApproval,
        answer: InstallAnswer,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.phase, InstallPhase::Ready { .. }) && self.questions().contains(&question)
        {
            self.answers.insert(question, answer);
            cx.notify();
        }
    }

    /// Selects or deselects one Target; deselecting all keeps the install in the Library only.
    pub(crate) fn toggle_target(&mut self, target_id: &str, cx: &mut Context<Self>) {
        if !matches!(self.phase, InstallPhase::Ready { .. }) {
            return;
        }
        if !self.excluded.remove(target_id) {
            self.excluded.insert(target_id.to_owned());
        }
        cx.notify();
    }

    pub(crate) fn toggle_details(&mut self, cx: &mut Context<Self>) {
        self.toggle(SheetSection::Details, cx);
    }

    fn answered(&self, answer: InstallAnswer) -> Vec<FileApproval> {
        self.questions()
            .into_iter()
            .filter(|question| self.answers.get(question) == Some(&answer))
            .collect()
    }

    /// Starts the decision bound to what was shown and the answers given. `None` until it can
    /// be confirmed.
    pub(crate) fn begin_confirm(&mut self, cx: &mut Context<Self>) -> Option<SheetConfirm> {
        if !self.can_confirm() {
            return None;
        }
        let allowed = self.answered(InstallAnswer::Allow);
        let declined = self.answered(InstallAnswer::DontAllow);
        let InstallPhase::Ready { subject, .. } = std::mem::take(&mut self.phase) else {
            return None;
        };
        let request_id = self.request.as_ref().map(|request| request.id.clone());
        let confirm = match &subject {
            SheetSubject::Install(preview) => SheetConfirm::Install {
                replace: match self.clash {
                    Some(ClashAnswer::ReplaceYours) => preview.replaceable_id().cloned(),
                    _ => None,
                },
                path: preview.address.clone(),
                reviewed: ReviewedInstall {
                    bundle_digest: Some(preview.bundle_digest.clone()),
                    allowed,
                    declined,
                    excluded_target_ids: self.excluded.iter().cloned().collect(),
                    request_id,
                    project_id: preview.project_id.clone(),
                },
            },
            SheetSubject::Approve(review) => SheetConfirm::Approve {
                resource_id: review.resource_id.clone(),
                approvals: allowed,
                request_id,
            },
        };
        self.phase = InstallPhase::Busy(subject);
        self.read.after_conflict = false;
        cx.notify();
        Some(confirm)
    }

    /// The install was refused for `line`, which no retry changes: the sheet stays with its
    /// answers and says why, without Retry.
    pub(crate) fn confirm_refused(&mut self, line: &'static str, cx: &mut Context<Self>) {
        self.confirm_ended(ConfirmOutcome::Refused(line), cx);
    }

    /// The decision changed nothing; the sheet stays with its answers.
    pub(crate) fn confirm_failed(&mut self, cx: &mut Context<Self>) {
        self.confirm_ended(ConfirmOutcome::Failed, cx);
    }

    /// The source changed since it was shown: the sheet reads it again and says why. Returns
    /// what to read, and the read's token.
    pub(crate) fn source_changed_since_review(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(SheetSource, ReadToken)> {
        let source = self.source()?;
        let request = self.request.take();
        let read = self.begin_loading(source.clone(), request, cx);
        self.read.after_conflict = true;
        Some((source, read))
    }

    /// Closes the sheet, stopping a read in flight; refused while a decision is in flight.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, InstallPhase::Busy(_)) {
            return;
        }
        self.read.token.cancel();
        *self = Self::default();
        cx.notify();
    }

    /// The decision committed, or the sheet's Library left the window: the sheet ends, whatever
    /// it holds, stopping a read in flight.
    pub(crate) fn finished(&mut self, cx: &mut Context<Self>) {
        self.read.token.cancel();
        *self = Self::default();
        cx.notify();
    }
}

#[cfg(test)]
#[path = "install_sheet_tests.rs"]
pub(crate) mod tests;
