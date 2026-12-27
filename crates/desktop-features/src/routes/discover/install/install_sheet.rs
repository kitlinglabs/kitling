//! The Install sheet's state: importing a skill folder, or a command-line trust request.
//!
//! No access is preselected (a command-line request's own answers excepted, shown for review):
//! the primary action stays disabled until every question of every file is answered, and it is
//! never optimistic. Nothing is ever left out for what it contains.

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InstallAnswer {
    Allow,
    DontAllow,
}

pub(crate) fn is_zip(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SheetSource {
    Folder(String),
    Archive { path: String },
    Resource(ResourceId),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SheetSubject {
    Install(Box<InstallPreview>),
    Approve(Box<ApprovalReview>),
}

impl SheetSubject {
    pub(crate) fn decisions(&self) -> &[InstallDecision] {
        match self {
            Self::Install(preview) => &preview.decisions,
            Self::Approve(review) => &review.decisions,
        }
    }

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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TrustRequestRef {
    pub(crate) id: String,
    pub(crate) digest: Option<BundleDigest>,
    pub(crate) allowed: Vec<FileApproval>,
    pub(crate) declined: Vec<FileApproval>,
    pub(crate) excluded_target_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum InstallPhase {
    #[default]
    Closed,
    Loading(SheetSource),
    Failed {
        source: SheetSource,
        failure: ReadFailure,
    },
    Refused {
        source: SheetSource,
        refusal: InstallRefusal,
    },
    Ready {
        subject: SheetSubject,
        outcome: ConfirmOutcome,
    },
    Busy(SheetSubject),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ConfirmOutcome {
    #[default]
    Clean,
    Failed,
    Refused(&'static str),
    SourceChanged,
}

impl ConfirmOutcome {
    pub(crate) const fn failed(self) -> bool {
        matches!(self, Self::Failed | Self::Refused(_))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClashAnswer {
    KeepBoth,
    ReplaceYours,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NameClash {
    SameFiles,
    Taken { replaceable: bool },
}

impl NameClash {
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

#[derive(Default)]
struct SheetRead {
    token: ReadToken,
    after_conflict: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SheetConfirm {
    Install {
        path: String,
        reviewed: ReviewedInstall,
        replace: Option<ResourceId>,
    },
    Approve {
        resource_id: ResourceId,
        approvals: Vec<FileApproval>,
        request_id: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum SheetSection {
    Details,
    Targets,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum InstallPlace {
    AllProjects,
    Project(String),
}

impl InstallPlace {
    pub(crate) fn project_id(&self) -> Option<&str> {
        match self {
            Self::AllProjects => None,
            Self::Project(project_id) => Some(project_id),
        }
    }
}

#[derive(Default)]
pub(crate) struct InstallSheet {
    chosen_place: Option<InstallPlace>,
    phase: InstallPhase,
    answers: BTreeMap<FileApproval, InstallAnswer>,
    excluded: BTreeSet<String>,
    open: BTreeSet<SheetSection>,
    request: Option<TrustRequestRef>,
    read: SheetRead,
    clash: Option<ClashAnswer>,
    opened: Option<runtime::opened_archives::OpenedArchive>,
}

impl InstallSheet {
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

    fn confirm_ended(&mut self, outcome: ConfirmOutcome, cx: &mut Context<Self>) {
        if !matches!(self.phase, InstallPhase::Busy(_)) {
            return;
        }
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

    fn toggle(&mut self, section: SheetSection, cx: &mut Context<Self>) {
        if !self.open.remove(&section) {
            self.open.insert(section);
        }
        cx.notify();
    }

    pub(crate) const fn source_changed(&self) -> bool {
        matches!(self.outcome(), ConfirmOutcome::SourceChanged)
    }

    pub(crate) const fn request(&self) -> Option<&TrustRequestRef> {
        self.request.as_ref()
    }

    pub(crate) const fn is_shown(&self) -> bool {
        !matches!(self.phase, InstallPhase::Closed)
    }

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
                        path: self.opened.as_ref().map_or_default(|opened| {
                            opened.archive().to_string_lossy().into_owned()
                        }),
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

    pub(crate) fn answer(&self, question: &FileApproval) -> Option<InstallAnswer> {
        self.answers.get(question).copied()
    }

    pub(crate) fn receives(&self, target_id: &str) -> bool {
        !self.excluded.contains(target_id)
    }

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

    pub(crate) fn unanswered(&self) -> usize {
        let clash =
            matches!(self.name_clash(), Some(NameClash::Taken { .. })) && self.clash.is_none();
        self.questions()
            .iter()
            .filter(|question| !self.answers.contains_key(*question))
            .count()
            + usize::from(clash)
    }

    pub(crate) fn name_clash(&self) -> Option<NameClash> {
        match &self.phase {
            InstallPhase::Ready { subject, .. } | InstallPhase::Busy(subject) => {
                subject.install_preview().and_then(NameClash::of)
            }
            _ => None,
        }
    }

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

    pub(crate) fn name_of_install(&self) -> Option<String> {
        match &self.phase {
            InstallPhase::Ready { subject, .. } | InstallPhase::Busy(subject) => subject
                .install_preview()
                .map(|preview| preview.name.clone()),
            _ => None,
        }
    }

    pub(crate) fn archive_name(&self) -> Option<String> {
        self.opened.as_ref().map(|opened| {
            opened
                .archive()
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
        })
    }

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

    pub(crate) const fn chosen_place(&self) -> Option<&InstallPlace> {
        self.chosen_place.as_ref()
    }

    /// Another place, and the read that shows the install there. `None` when it is the place
    /// chosen already, or while an install into the shown place runs.
    pub(crate) fn choose_place(
        &mut self,
        place: InstallPlace,
        cx: &mut Context<Self>,
    ) -> Option<(SheetSource, ReadToken)> {
        if self.chosen_place.as_ref() == Some(&place) || matches!(self.phase, InstallPhase::Busy(_))
        {
            return None;
        }
        self.chosen_place = Some(place);
        self.read_again(cx)
    }

    /// Reads the shown source again. `None` while its install runs: an opened zip's files are
    /// deleted when it is read again, and the install still reads them.
    pub(crate) fn read_again(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(SheetSource, ReadToken)> {
        if matches!(self.phase, InstallPhase::Busy(_)) {
            return None;
        }
        let source = self.source()?;
        let request = self.request.clone();
        let read = self.begin_loading(source.clone(), request, cx);
        Some((source, read))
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
                // Keep both is chosen until the person says otherwise: nothing of theirs changes.
                self.clash = match subject.install_preview().and_then(NameClash::of) {
                    Some(NameClash::Taken { replaceable: true })
                        if self.clash == Some(ClashAnswer::ReplaceYours) =>
                    {
                        self.clash
                    }
                    Some(NameClash::Taken { .. }) => Some(ClashAnswer::KeepBoth),
                    Some(NameClash::SameFiles) | None => None,
                };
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

    pub(crate) fn confirm_refused(&mut self, line: &'static str, cx: &mut Context<Self>) {
        self.confirm_ended(ConfirmOutcome::Refused(line), cx);
    }

    pub(crate) fn confirm_failed(&mut self, cx: &mut Context<Self>) {
        self.confirm_ended(ConfirmOutcome::Failed, cx);
    }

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

    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, InstallPhase::Busy(_)) {
            return;
        }
        self.read.token.cancel();
        *self = Self::default();
        cx.notify();
    }

    pub(crate) fn finished(&mut self, cx: &mut Context<Self>) {
        self.read.token.cancel();
        *self = Self::default();
        cx.notify();
    }
}

#[cfg(test)]
#[path = "install_sheet_tests.rs"]
pub(crate) mod tests;
