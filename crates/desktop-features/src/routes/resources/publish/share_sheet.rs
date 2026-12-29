//! The Share sheet: More actions → Share on a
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
pub(crate) use crate::presenters::CANCEL;
pub(crate) const LOADING_MARKETPLACES: &str = "Finding marketplaces";
pub(crate) const COULDNT_FIND_MARKETPLACES: &str = "Couldn't look for marketplaces.";
pub(crate) const UPDATE_IT_THERE: &str = "Update it there";
pub(crate) const REPLACE_WITH_YOURS: &str = "Replace with yours";
pub(crate) const LOCATE: &str = "Locate";
pub(crate) const REPLACE_DETAIL: &str =
    "Replacing puts back the version in Kitling. Git shows what changed before you commit.";
pub(crate) const CHOOSE: &str = "Choose";

pub(crate) fn share_title(skill: &str) -> String {
    format!("Share {skill}")
}

pub(crate) fn marketplace_title(skill: &str) -> String {
    format!("Add {skill} to a marketplace")
}

pub(crate) fn add_to(name: &str) -> String {
    format!("Add to {name}")
}

pub(crate) fn files_to_add(count: usize) -> String {
    match count {
        1 => "1 file to add".to_owned(),
        count => format!("{count} files to add"),
    }
}

pub(crate) fn files_differ(count: usize) -> String {
    match count {
        1 => "1 file differs".to_owned(),
        count => format!("{count} files differ"),
    }
}

pub(crate) fn changed_title(skill: &str, marketplace: &str) -> String {
    format!("{skill} was changed in {marketplace}")
}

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

pub(crate) fn exported_line(file: &Path) -> String {
    format!(
        "Saved {}.",
        file.file_name().map_or_else(
            || file.display().to_string(),
            |name| name.to_string_lossy().into_owned()
        )
    )
}

pub(crate) fn export_file_name(slug: &str) -> String {
    format!("{slug}.{}", runtime::marketplace_publish::EXPORT_EXTENSION)
}

pub(crate) fn with_export_extension(path: PathBuf) -> PathBuf {
    let extension = runtime::marketplace_publish::EXPORT_EXTENSION;
    if path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().ends_with(&format!(".{extension}")))
    {
        return path;
    }
    let mut name = path.file_name().map_or_default(ToOwned::to_owned);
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

fn sentence(text: &str) -> String {
    let text = text.trim_end_matches(['.', ' ']);
    format!("{text}.")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MarketplaceRow {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) status: CandidateStatus,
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

    pub(crate) const fn enabled(&self) -> bool {
        matches!(
            self.status,
            CandidateStatus::Marketplace | CandidateStatus::NotAMarketplaceYet
        )
    }

    pub(crate) fn destination(&self) -> Destination {
        if self.chosen {
            Destination::Chosen(self.path.clone())
        } else {
            Destination::Candidate(self.path.clone())
        }
    }

    /// The row's accessible description, read after its name (the marketplace's name, as the
    /// row shows it): its folder, and why it can't be chosen.
    pub(crate) fn description(&self, home: Option<&str>) -> String {
        let folder = self.folder(home);
        disabled_reason(&self.status)
            .map_or_else(|| folder.clone(), |reason| format!("{folder}, {reason}"))
    }

    pub(crate) fn folder(&self, home: Option<&str>) -> String {
        crate::routes::resources::resource_presenters::home_shortened(
            &self.path.to_string_lossy(),
            home,
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ShareRequest(u64);

impl ShareRequest {
    pub(crate) const fn new(id: u64) -> Self {
        Self(id)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum Candidates {
    #[default]
    Loading,
    Failed,
    Ready(Vec<MarketplaceRow>),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum FilesPreview {
    #[default]
    Loading,
    Ready(Vec<PathBuf>),
    Unavailable,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct MarketplaceStep {
    pub(crate) candidates: Candidates,
    pub(crate) selected: Option<usize>,
    pub(crate) files: FilesPreview,
    pub(crate) files_open: bool,
    pub(crate) busy: bool,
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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum ShareStep {
    #[default]
    Closed,
    Choose,
    Exporting,
    Exported(PathBuf),
    ExportFailed(String),
    Marketplace(MarketplaceStep),
    Added {
        name: String,
        folder: PathBuf,
        wrote_files: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SharedSkill {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) slug: String,
}

#[derive(Default)]
pub(crate) struct ShareSheet {
    skill: Option<SharedSkill>,
    step: ShareStep,
    candidates_request: Option<ShareRequest>,
    preview_request: Option<ShareRequest>,
    /// The export or publish the sheet waits for. Both can outlive the sheet they began in.
    write_request: Option<ShareRequest>,
    last_request: u64,
}

impl ShareSheet {
    pub(crate) const fn step(&self) -> &ShareStep {
        &self.step
    }

    pub(crate) const fn skill(&self) -> Option<&SharedSkill> {
        self.skill.as_ref()
    }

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

    pub(crate) fn open(&mut self, skill: SharedSkill, cx: &mut Context<Self>) {
        self.skill = Some(skill);
        self.step = ShareStep::Choose;
        self.candidates_request = None;
        self.preview_request = None;
        self.write_request = None;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn open_marketplace(
        &mut self,
        skill: SharedSkill,
        cx: &mut Context<Self>,
    ) -> ShareRequest {
        self.skill = Some(skill);
        self.show_marketplace(cx)
    }

    pub(crate) fn show_marketplace(&mut self, cx: &mut Context<Self>) -> ShareRequest {
        let request = self.next_request();
        self.candidates_request = Some(request);
        self.preview_request = None;
        self.write_request = None;
        self.step = ShareStep::Marketplace(MarketplaceStep::default());
        cx.notify();
        request
    }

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
        cx.notify();
        let listed = result.map(|candidates| {
            candidates
                .into_iter()
                .map(MarketplaceRow::from_candidate)
                .collect::<Vec<_>>()
        });
        if let Err(error) = &listed {
            tracing::info!(%error, "could not list marketplace candidates");
        }
        // Folders chosen while the list was read stay in it, and so does the selection: Publish
        // writes to the row selected.
        if let Candidates::Ready(chosen) = &mut step.candidates {
            let selected = step
                .selected
                .and_then(|index| chosen.get(index))
                .map(|row| row.path.clone());
            let mut rows = listed.unwrap_or_default();
            for row in std::mem::take(chosen) {
                if !rows.iter().any(|listed| listed.path == row.path) {
                    rows.push(row);
                }
            }
            step.selected = selected.and_then(|path| rows.iter().position(|row| row.path == path));
            *chosen = rows;
            return None;
        }
        let Ok(rows) = listed else {
            step.candidates = Candidates::Failed;
            return None;
        };
        let first = rows.iter().position(MarketplaceRow::enabled);
        step.candidates = Candidates::Ready(rows);
        first.and_then(|index| self.select(index, cx))
    }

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
                    .map_or_default(|name| name.to_string_lossy().into_owned()),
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

    pub(crate) fn begin_publish(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(ShareRequest, MarketplaceRow)> {
        let step = self.marketplace_mut()?;
        if step.busy {
            return None;
        }
        let row = step.selected_row()?.clone();
        step.busy = true;
        step.error = None;
        let request = self.next_request();
        self.write_request = Some(request);
        cx.notify();
        Some((request, row))
    }

    pub(crate) fn publish_ended(
        &mut self,
        request: ShareRequest,
        name: &str,
        result: Result<(PathBuf, bool), &PublishFailure>,
        cx: &mut Context<Self>,
    ) {
        if self.write_request != Some(request) {
            return;
        }
        self.write_request = None;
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

    /// The save panel is asking where the copy goes.
    pub(crate) const fn begin_export(&mut self) -> ShareRequest {
        let request = self.next_request();
        self.write_request = Some(request);
        request
    }

    pub(crate) fn exporting(&mut self, request: ShareRequest, cx: &mut Context<Self>) {
        if self.write_request != Some(request) {
            return;
        }
        self.step = ShareStep::Exporting;
        cx.notify();
    }

    pub(crate) fn export_ended(
        &mut self,
        request: ShareRequest,
        result: Result<PathBuf, String>,
        cx: &mut Context<Self>,
    ) {
        if self.write_request != Some(request) {
            return;
        }
        self.write_request = None;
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
        self.write_request = None;
        cx.notify();
    }
}

#[cfg(test)]
#[path = "share_sheet_tests.rs"]
mod tests;
