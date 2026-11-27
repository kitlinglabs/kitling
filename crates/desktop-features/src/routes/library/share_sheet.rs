//! The Share sheet (docs/marketplace-publishing-plan.md, Desktop): More actions → Share on a
//! Skill offers Export a copy (its folder saved as one file) and Add to a marketplace, which
//! lists the marketplace clones Kitling knows as radio rows and ends on a Done step. Its copy
//! lives here, beside the state it describes, so the view only lays it out.

use domain::identifiers::ResourceId;
use gpui::Context;
use runtime::marketplace_publish::{Candidate, CandidateStatus, Destination, PublishFailure};
use std::path::{Path, PathBuf};

pub(crate) const SHARE: &str = "Share";
pub(crate) const EXPORT_A_COPY: &str = "Export a copy";
pub(crate) const EXPORT_A_COPY_DETAIL: &str = "Save the skill's folder as one file.";
pub(crate) const ADD_TO_A_MARKETPLACE: &str = "Add to a marketplace";
pub(crate) const ADD_TO_A_MARKETPLACE_DETAIL: &str =
    "Copy it into a git repo your team installs from.";
pub(crate) const MARKETPLACE_LINE: &str =
    "Kitling copies it into your local copy of the repo. Commit and push to publish it.";
pub(crate) const CHOOSE_ANOTHER_FOLDER: &str = "Choose another folder";
/// Choose another folder's label while no folder is listed to choose instead of.
pub(crate) const CHOOSE_A_FOLDER: &str = "Choose a folder";
pub(crate) const START_A_NEW_MARKETPLACE: &str = "Start a new marketplace";
pub(crate) const NO_MARKETPLACES: &str = "No marketplace repos found on this Mac yet.";
pub(crate) const NOT_A_MARKETPLACE_YET: &str =
    "This repo has no plugin catalog, so it isn't a marketplace yet.";
pub(crate) const MAKE_IT_A_MARKETPLACE: &str = "Make it a marketplace";
pub(crate) const HAS_OTHER_CODE: &str = "This repo has other code. To share skills with people working in it, add it as a Project instead.";
pub(crate) const SHOW_IN_FINDER: &str = "Show in Finder";
pub(crate) const DONE: &str = "Done";
pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const LOADING_MARKETPLACES: &str = "Finding marketplaces";
pub(crate) const COULDNT_FIND_MARKETPLACES: &str = "Couldn't look for marketplaces.";
pub(crate) const UPDATE_IT_THERE: &str = "Update it there";
pub(crate) const REPLACE_WITH_YOURS: &str = "Replace with yours";
pub(crate) const LOCATE: &str = "Locate";
pub(crate) const REPLACE_DETAIL: &str =
    "Replacing puts back the version in Kitling. Git shows what changed before you commit.";
/// What the folder pickers say on their button.
pub(crate) const CHOOSE: &str = "Choose";

/// The Share sheet's title: "Share ui-ux-review".
pub(crate) fn share_title(skill: &str) -> String {
    format!("Share {skill}")
}

/// The marketplace step's title: "Add ui-ux-review to a marketplace".
pub(crate) fn marketplace_title(skill: &str) -> String {
    format!("Add {skill} to a marketplace")
}

/// The marketplace step's primary action for a marketplace: "Add to team-plugins".
pub(crate) fn add_to(name: &str) -> String {
    format!("Add to {name}")
}

/// More actions on a Skill whose publication has an older version: "Update in team-plugins".
pub(crate) fn update_in(name: &str) -> String {
    format!("Update in {name}")
}

/// The collapsed list of what a publish writes: "3 files to add".
pub(crate) fn files_to_add(count: usize) -> String {
    match count {
        1 => "1 file to add".to_owned(),
        count => format!("{count} files to add"),
    }
}

/// The changed-there dialog's collapsed list: "1 file differs".
pub(crate) fn files_differ(count: usize) -> String {
    match count {
        1 => "1 file differs".to_owned(),
        count => format!("{count} files differ"),
    }
}

/// The changed-there dialog's title: "ui-ux-review was changed in team-plugins".
pub(crate) fn changed_title(skill: &str, marketplace: &str) -> String {
    format!("{skill} was changed in {marketplace}")
}

/// The Done step: what happened, and that the commit and push are the user's.
pub(crate) fn added_line(name: &str, wrote_files: bool) -> String {
    if wrote_files {
        format!(
            "Added to {name}. Next, commit and push the change. Anyone who follows {name} gets \
             the skill after that."
        )
    } else {
        format!("{name} already has this version. There is nothing new to commit.")
    }
}

/// Export a copy's Done step: "Saved ui-ux-review.zip."
pub(crate) fn exported_line(file: &Path) -> String {
    format!(
        "Saved {}.",
        file.file_name().map_or_else(
            || file.display().to_string(),
            |name| name.to_string_lossy().into_owned()
        )
    )
}

/// Export a copy's suggested file name: the Skill's folder name and the archive's extension.
pub(crate) fn export_file_name(slug: &str) -> String {
    format!("{slug}.{}", runtime::marketplace_publish::EXPORT_EXTENSION)
}

/// `path` with the archive's extension, added when the person typed a name without it.
pub(crate) fn with_export_extension(path: PathBuf) -> PathBuf {
    let extension = runtime::marketplace_publish::EXPORT_EXTENSION;
    if path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().ends_with(&format!(".{extension}")))
    {
        return path;
    }
    let mut name = path.file_name().map(ToOwned::to_owned).unwrap_or_default();
    name.push(format!(".{extension}"));
    path.with_file_name(name)
}

/// Why a candidate row can't be chosen, said under its name; `None` for one that can.
pub(crate) fn disabled_reason(status: &CandidateStatus) -> Option<String> {
    match status {
        CandidateStatus::Marketplace | CandidateStatus::NotAMarketplaceYet => None,
        CandidateStatus::HasOtherCode => Some(HAS_OTHER_CODE.to_owned()),
        CandidateStatus::Unsupported(why) => Some(sentence(&format!(
            "It has a catalog Kitling can't add to: {why}"
        ))),
    }
}

/// What a failed publish into `name` says in the sheet (a changed folder asks instead).
pub(crate) fn failure_line(name: &str, failure: &PublishFailure) -> String {
    if let Some(why) = failure.unsupported_reason() {
        return sentence(&format!("{name} has a catalog Kitling can't add to: {why}"));
    }
    match failure {
        PublishFailure::NotACandidate(_) => {
            format!("{name} isn't offered here any more. Choose it with {CHOOSE_ANOTHER_FOLDER}")
        }
        PublishFailure::HasOtherCode | PublishFailure::NotASkill => failure.to_string(),
        PublishFailure::ChangedThere(_) => changed_title("The skill", name),
        PublishFailure::Publish(error) => sentence(&format!("Couldn't add to {name}: {error}")),
        PublishFailure::Library(detail) => sentence(&format!("Couldn't add to {name}: {detail}")),
    }
}

/// `text` ending in one full stop.
fn sentence(text: &str) -> String {
    let text = text.trim_end_matches(['.', ' ']);
    format!("{text}.")
}

/// One marketplace the sheet offers: a candidate Kitling found, or a folder the user chose.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MarketplaceRow {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) status: CandidateStatus,
    /// Chosen in a folder picker, so a publish names it as the user's choice.
    pub(crate) chosen: bool,
}

impl MarketplaceRow {
    fn from_candidate(candidate: Candidate) -> Self {
        Self {
            path: candidate.path,
            name: candidate.name,
            status: candidate.status,
            chosen: false,
        }
    }

    /// Whether the row can be chosen.
    pub(crate) const fn enabled(&self) -> bool {
        matches!(
            self.status,
            CandidateStatus::Marketplace | CandidateStatus::NotAMarketplaceYet
        )
    }

    /// Where a publish into this row writes.
    pub(crate) fn destination(&self) -> Destination {
        if self.chosen {
            Destination::Chosen(self.path.clone())
        } else {
            Destination::Candidate(self.path.clone())
        }
    }

    /// The row's accessible description, read after its name (the marketplace's name, as the
    /// row shows it): its folder, and why it can't be chosen.
    pub(crate) fn description(&self) -> String {
        let folder = self.folder();
        disabled_reason(&self.status)
            .map_or_else(|| folder.clone(), |reason| format!("{folder}, {reason}"))
    }

    /// The folder as the row shows it, the home folder as `~`.
    pub(crate) fn folder(&self) -> String {
        crate::routes::settings::agents_settings::display_path(&self.path)
    }
}

/// A read the sheet waits for: only its answer fills the sheet, so one for a sheet that closed
/// or moved on is dropped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ShareRequest(u64);

impl ShareRequest {
    pub(crate) const fn new(id: u64) -> Self {
        Self(id)
    }
}

/// The candidates' read.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum Candidates {
    #[default]
    Loading,
    Failed,
    Ready(Vec<MarketplaceRow>),
}

/// The files the selected row's publish writes, once read.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum FilesPreview {
    #[default]
    Loading,
    /// Relative to the clone.
    Ready(Vec<PathBuf>),
    /// The publish would be refused; the primary action says why when pressed.
    Unavailable,
}

/// The marketplace step.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct MarketplaceStep {
    pub(crate) candidates: Candidates,
    pub(crate) selected: Option<usize>,
    pub(crate) files: FilesPreview,
    pub(crate) files_open: bool,
    /// A publish runs.
    pub(crate) busy: bool,
    /// The last publish failed, in words.
    pub(crate) error: Option<String>,
}

impl MarketplaceStep {
    pub(crate) fn rows(&self) -> &[MarketplaceRow] {
        match &self.candidates {
            Candidates::Ready(rows) => rows,
            _ => &[],
        }
    }

    pub(crate) fn selected_row(&self) -> Option<&MarketplaceRow> {
        self.selected.and_then(|index| self.rows().get(index))
    }
}

/// Where the sheet is.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum ShareStep {
    #[default]
    Closed,
    /// Export a copy or Add to a marketplace.
    Choose,
    /// The copy is being saved.
    Exporting,
    /// The copy is saved at this path.
    Exported(PathBuf),
    /// Saving the copy failed, in words.
    ExportFailed(String),
    Marketplace(MarketplaceStep),
    /// The Skill is in the marketplace `name`; `folder` is its folder there.
    Added {
        name: String,
        folder: PathBuf,
        wrote_files: bool,
    },
}

/// The Skill the sheet shares.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SharedSkill {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) slug: String,
}

/// The Share sheet's state.
#[derive(Default)]
pub(crate) struct ShareSheet {
    skill: Option<SharedSkill>,
    step: ShareStep,
    /// The candidates' read the sheet waits for.
    candidates_request: Option<ShareRequest>,
    /// The selected row's preview read the sheet waits for.
    preview_request: Option<ShareRequest>,
    last_request: u64,
}

impl ShareSheet {
    pub(crate) const fn step(&self) -> &ShareStep {
        &self.step
    }

    pub(crate) const fn skill(&self) -> Option<&SharedSkill> {
        self.skill.as_ref()
    }

    /// The sheet's title for its step.
    pub(crate) fn title(&self) -> String {
        let name = self.skill.as_ref().map_or("", |skill| skill.name.as_str());
        match &self.step {
            ShareStep::Marketplace(_) | ShareStep::Added { .. } => marketplace_title(name),
            _ => share_title(name),
        }
    }

    const fn next_request(&mut self) -> ShareRequest {
        self.last_request += 1;
        ShareRequest(self.last_request)
    }

    const fn marketplace_mut(&mut self) -> Option<&mut MarketplaceStep> {
        match &mut self.step {
            ShareStep::Marketplace(step) => Some(step),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) const fn marketplace(&self) -> Option<&MarketplaceStep> {
        match &self.step {
            ShareStep::Marketplace(step) => Some(step),
            _ => None,
        }
    }

    /// Opens on Export a copy or Add to a marketplace for `skill`.
    pub(crate) fn open(&mut self, skill: SharedSkill, cx: &mut Context<Self>) {
        self.skill = Some(skill);
        self.step = ShareStep::Choose;
        self.candidates_request = None;
        self.preview_request = None;
        cx.notify();
    }

    /// Opens straight on the marketplace step, waiting for its candidates.
    #[cfg(test)]
    pub(crate) fn open_marketplace(
        &mut self,
        skill: SharedSkill,
        cx: &mut Context<Self>,
    ) -> ShareRequest {
        self.skill = Some(skill);
        self.show_marketplace(cx)
    }

    /// Add to a marketplace: the marketplace step, waiting for its candidates.
    pub(crate) fn show_marketplace(&mut self, cx: &mut Context<Self>) -> ShareRequest {
        let request = self.next_request();
        self.candidates_request = Some(request);
        self.preview_request = None;
        self.step = ShareStep::Marketplace(MarketplaceStep::default());
        cx.notify();
        request
    }

    /// Takes the candidates `request` read. The first row that can be chosen is selected, and
    /// returns the preview read it needs.
    pub(crate) fn receive_candidates(
        &mut self,
        request: ShareRequest,
        result: Result<Vec<Candidate>, String>,
        cx: &mut Context<Self>,
    ) -> Option<(ShareRequest, PathBuf)> {
        if self.candidates_request != Some(request) {
            return None;
        }
        self.candidates_request = None;
        let step = self.marketplace_mut()?;
        match result {
            Ok(candidates) => {
                step.candidates = Candidates::Ready(
                    candidates
                        .into_iter()
                        .map(MarketplaceRow::from_candidate)
                        .collect(),
                );
            }
            Err(error) => {
                tracing::info!(%error, "could not list marketplace candidates");
                step.candidates = Candidates::Failed;
                cx.notify();
                return None;
            }
        }
        let first = step.rows().iter().position(MarketplaceRow::enabled);
        cx.notify();
        first.and_then(|index| self.select(index, cx))
    }

    /// Selects the row `index` if it can be chosen; returns the preview read it needs.
    pub(crate) fn select(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<(ShareRequest, PathBuf)> {
        let step = self.marketplace_mut()?;
        let path = step
            .rows()
            .get(index)
            .filter(|row| row.enabled())?
            .path
            .clone();
        if step.selected == Some(index) && step.files != FilesPreview::Unavailable {
            return None;
        }
        step.selected = Some(index);
        step.files = FilesPreview::Loading;
        step.files_open = false;
        step.error = None;
        let request = self.next_request();
        self.preview_request = Some(request);
        cx.notify();
        Some((request, path))
    }

    /// Takes the files `request` previewed for the selected row.
    pub(crate) fn receive_preview(
        &mut self,
        request: ShareRequest,
        result: Result<Vec<PathBuf>, String>,
        cx: &mut Context<Self>,
    ) {
        if self.preview_request != Some(request) {
            return;
        }
        self.preview_request = None;
        if let Some(step) = self.marketplace_mut() {
            step.files = match result {
                Ok(files) => FilesPreview::Ready(files),
                Err(error) => {
                    tracing::info!(%error, "could not preview a publish");
                    FilesPreview::Unavailable
                }
            };
            cx.notify();
        }
    }

    /// A folder the user chose in a picker, read as `status`: added as a row (once) and selected
    /// when it can be chosen. Returns the preview read it needs.
    pub(crate) fn add_chosen(
        &mut self,
        path: PathBuf,
        status: CandidateStatus,
        cx: &mut Context<Self>,
    ) -> Option<(ShareRequest, PathBuf)> {
        let step = self.marketplace_mut()?;
        let rows = match &mut step.candidates {
            Candidates::Ready(rows) => rows,
            candidates => {
                *candidates = Candidates::Ready(Vec::new());
                let Candidates::Ready(rows) = candidates else {
                    return None;
                };
                rows
            }
        };
        let index = if let Some(index) = rows.iter().position(|row| row.path == path) {
            rows[index].status = status;
            index
        } else {
            rows.push(MarketplaceRow {
                name: path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                path,
                status,
                chosen: true,
            });
            rows.len() - 1
        };
        let enabled = rows[index].enabled();
        cx.notify();
        if !enabled {
            // A folder that can't be chosen says why on its row; nothing else is selected.
            step.selected = None;
            step.files = FilesPreview::Loading;
            return None;
        }
        self.select(index, cx)
    }

    pub(crate) fn toggle_files(&mut self, cx: &mut Context<Self>) {
        if let Some(step) = self.marketplace_mut() {
            step.files_open = !step.files_open;
            cx.notify();
        }
    }

    /// The selected row, for the primary action, unless a publish already runs.
    pub(crate) fn begin_publish(&mut self, cx: &mut Context<Self>) -> Option<MarketplaceRow> {
        let step = self.marketplace_mut()?;
        if step.busy {
            return None;
        }
        let row = step.selected_row()?.clone();
        step.busy = true;
        step.error = None;
        cx.notify();
        Some(row)
    }

    /// The publish into `name` ended: the Done step, or its error in the sheet. A changed
    /// folder only ends the busy state; the dialog asks.
    pub(crate) fn publish_ended(
        &mut self,
        name: &str,
        result: Result<(PathBuf, bool), &PublishFailure>,
        cx: &mut Context<Self>,
    ) {
        let Some(step) = self.marketplace_mut() else {
            return;
        };
        match result {
            Ok((folder, wrote_files)) => {
                self.step = ShareStep::Added {
                    name: name.to_owned(),
                    folder,
                    wrote_files,
                };
            }
            Err(PublishFailure::ChangedThere(_)) => step.busy = false,
            Err(failure) => {
                step.busy = false;
                step.error = Some(failure_line(name, failure));
            }
        }
        cx.notify();
    }

    /// Export a copy chose its file: saving.
    pub(crate) fn exporting(&mut self, cx: &mut Context<Self>) {
        self.step = ShareStep::Exporting;
        cx.notify();
    }

    /// The copy was saved at `path`, or failed.
    pub(crate) fn export_ended(&mut self, result: Result<PathBuf, String>, cx: &mut Context<Self>) {
        if self.step != ShareStep::Exporting {
            return;
        }
        self.step = match result {
            Ok(path) => ShareStep::Exported(path),
            Err(error) => {
                ShareStep::ExportFailed(sentence(&format!("Couldn't save the copy: {error}")))
            }
        };
        cx.notify();
    }

    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.step = ShareStep::Closed;
        self.skill = None;
        self.candidates_request = None;
        self.preview_request = None;
        cx.notify();
    }
}

#[cfg(test)]
#[path = "share_sheet_tests.rs"]
mod tests;
