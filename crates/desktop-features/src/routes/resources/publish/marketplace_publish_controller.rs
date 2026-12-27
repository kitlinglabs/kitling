//! Share on a Skill: Export a copy, or Add to a
//! marketplace, which writes the Skill into the user's clone of a marketplace repository; the
//! user commits and pushes it. Also the Skill's Marketplace rows: Update it there, Replace with
//! yours (after the changed-there dialog), and Locate. Every outcome shows in the sheet, the
//! dialog, or under the row, never as a toast.

use crate::routes::resources::publish::publications::{
    PublicationAction, Publications, ReplaceDialog, ReplaceTarget,
};
use crate::routes::resources::publish::share_sheet::{
    CHOOSE, ShareRequest, ShareSheet, ShareStep, SharedSkill, changed_title, export_file_name,
    failure_line, with_export_extension,
};
use crate::routes::resources::publish::share_sheet_view::{
    ReplaceDialogView, ShareSheetView, SheetPart,
};
use crate::shell::library_link::LibraryLink;
use crate::shell::sheet_dialogs::LazySheet;
use crate::shell::sheet_dialogs::Sheet;
use desktop_app::supervisor::{ApplicationSupervisor, SupervisorRequestError};
use domain::identifiers::ResourceId;
use engine::publication::OnChangedThere;
use gpui::{
    App, AppContext as _, Context, Focusable as _, IntoElement as _, SharedString, Task, Window,
};
use runtime::marketplace_publish::{CandidateStatus, Destination, PublishFailure, Published};
use std::path::{Path, PathBuf};

/// The Library is not open, so nothing can be published.
fn not_open() -> PublishFailure {
    PublishFailure::Library(SupervisorRequestError::NotOpen.to_string())
}

/// Asks for a folder through the shared picker. A picker that could not be shown is logged and
/// ends like Cancel: every outcome here shows in the sheet or under a row, never as a toast,
/// and there is nothing yet to show it under.
fn choose_folder(cx: &App) -> impl Future<Output = Option<PathBuf>> + use<> {
    let chosen = crate::features::library_file::choose_folder(CHOOSE, cx);
    async move {
        chosen.await.unwrap_or_else(|error| {
            tracing::warn!(%error, "the folder picker could not be shown");
            None
        })
    }
}

fn choose_save_path(name: &str, cx: &App) -> Task<Option<PathBuf>> {
    if let Some(answer) = crate::features::library_file::panel_answer(cx) {
        return Task::ready(Some(answer));
    }
    let folder = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let chosen = cx.prompt_for_new_path(&folder, Some(name));
    cx.background_spawn(async move { chosen.await.ok()?.ok()? })
}

fn skill_folder(published: &Published) -> PathBuf {
    published
        .publication
        .clone_path
        .join(&published.publication.skill_path)
}

/// Share on a Skill and its Marketplace rows: the share sheet, the changed-there dialog, and
/// each Skill's publications. It reads the open Library through its [`LibraryLink`].
pub(crate) struct PublishFlow {
    link: LibraryLink,
    share_sheet: LazySheet<ShareSheet>,
    publications: gpui::Entity<Publications>,
    replace_dialog: LazySheet<ReplaceDialog>,
}

impl PublishFlow {
    pub(crate) fn new(link: LibraryLink, cx: &mut Context<Self>) -> Self {
        Self {
            link,
            share_sheet: LazySheet::default(),
            publications: cx.new(|_| Publications::default()),
            replace_dialog: LazySheet::default(),
        }
    }

    /// Ends the share sheet and the changed-there dialog when the window switches Library. It
    /// reads nothing through the link, so the session may call it while it updates.
    pub(crate) fn close_for_switch(&mut self, cx: &mut Context<Self>) {
        if let Some(sheet) = self.share_sheet.existing() {
            sheet.update(cx, ShareSheet::close);
        }
        if let Some(dialog) = self.replace_dialog.existing() {
            dialog.update(cx, ReplaceDialog::close);
        }
    }

    /// Where the share sheet is, once it has opened.
    #[cfg(test)]
    pub(crate) fn share_step(&self, cx: &App) -> Option<ShareStep> {
        self.share_sheet
            .existing()
            .map(|sheet| sheet.read(cx).step().clone())
    }

    pub(crate) const fn publications(&self) -> &gpui::Entity<Publications> {
        &self.publications
    }

    pub(crate) fn open_share(&self, skill: SharedSkill, window: &Window, cx: &mut Context<Self>) {
        if self.link.sheet_open(cx) {
            return;
        }
        self.share_sheet
            .entity(cx)
            .update(cx, |sheet, cx| sheet.open(skill, cx));
        self.show_share_sheet(window, cx);
    }

    fn show_share_sheet(&self, window: &Window, cx: &mut Context<Self>) {
        let controller = cx.entity();
        let sheet = self.share_sheet.entity(cx);
        let body = cx.new(|cx| {
            ShareSheetView::new(SheetPart::Body, sheet.clone(), controller.downgrade(), cx)
        });
        let footer = cx.new(|cx| {
            ShareSheetView::new(SheetPart::Footer, sheet.clone(), controller.downgrade(), cx)
        });
        let focus = body.read(cx).focus_handle(cx);
        let (title, closing) = (sheet.clone(), sheet.clone());
        let opened = crate::shell::sheet_dialogs::open_sheet_dialog(
            self.link.sheet_dialogs(),
            Sheet::Share,
            move |cx| title.read(cx).title().into(),
            window,
            cx,
            move |spec, _, _| {
                let spec = spec
                    .body_view(body)
                    .footer_view(footer)
                    .initial_focus(move |_, _| Some(focus.clone()))
                    .on_ok(move |window, cx| {
                        controller.update(cx, |this, cx| this.share_return(window, cx));
                        false
                    })
                    .on_cancel(move |_, cx| {
                        // A publish that runs still ends; only the sheet goes.
                        sheet.update(cx, ShareSheet::close);
                        true
                    });
                (spec, ())
            },
        );
        // Nowhere to show it: nothing is being shared.
        if opened.is_err() {
            closing.update(cx, ShareSheet::close);
        }
    }

    fn share_return(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.share_sheet.existing().cloned() else {
            return;
        };
        match sheet.read(cx).step() {
            ShareStep::Marketplace(_) => self.share_publish(window, cx),
            ShareStep::Exported(_) | ShareStep::Added { .. } => self.cancel_share(window, cx),
            _ => {}
        }
    }

    pub(crate) fn cancel_share(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sheet) = self.share_sheet.existing().cloned() {
            sheet.update(cx, ShareSheet::close);
        }
        self.link.close_sheet(Sheet::Share, cx);
    }

    pub(crate) fn share_show_in_finder(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.share_sheet.existing() else {
            return;
        };
        let path = match sheet.read(cx).step() {
            ShareStep::Exported(path) | ShareStep::Added { folder: path, .. } => path.clone(),
            _ => return,
        };
        cx.reveal_path(&path);
    }

    pub(crate) fn share_export_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(skill) = self
            .share_sheet
            .existing()
            .and_then(|sheet| sheet.read(cx).skill().cloned())
        else {
            return;
        };
        let chosen = choose_save_path(&export_file_name(&skill.slug), cx);
        let library = self.link.library_id(cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = chosen.await else {
                return;
            };
            let path = with_export_extension(path);
            let Ok(Some(task)) = this.update(cx, |this, cx| {
                if let Some(sheet) = this.share_sheet.existing() {
                    sheet.update(cx, ShareSheet::exporting);
                }
                let library = library?;
                Some(
                    cx.global::<ApplicationSupervisor>()
                        .handle()
                        .export_skill_copy(&library, skill.resource_id.clone(), path.clone(), cx),
                )
            }) else {
                let _ = this.update(cx, |this, cx| {
                    if let Some(sheet) = this.share_sheet.existing() {
                        sheet.update(cx, |sheet, cx| {
                            sheet.export_ended(Err(not_open().to_string()), cx);
                        });
                    }
                });
                return;
            };
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(sheet) = this.share_sheet.existing() {
                    sheet.update(cx, |sheet, cx| {
                        sheet.export_ended(
                            result.map(|()| path).map_err(|failure| failure.to_string()),
                            cx,
                        );
                    });
                }
            });
        })
        .detach();
    }

    pub(crate) fn share_show_marketplaces(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.share_sheet.existing().cloned() else {
            return;
        };
        if sheet.read(cx).skill().is_none() {
            return;
        }
        let request = sheet.update(cx, ShareSheet::show_marketplace);
        let read = self.link.library_id(cx).map_or_else(
            || Task::ready(Err(SupervisorRequestError::NotOpen)),
            |library| {
                cx.global::<ApplicationSupervisor>()
                    .handle()
                    .publish_candidates(&library, cx)
            },
        );
        cx.spawn(async move |this, cx| {
            let result = read.await.map_err(|error| error.to_string());
            let preview = sheet.update(cx, |sheet, cx| {
                sheet.receive_candidates(request, result, cx)
            });
            if let Some((request, path)) = preview {
                let _ = this.update(cx, |this, cx| this.read_share_preview(request, path, cx));
            }
        })
        .detach();
    }

    fn read_share_preview(&self, request: ShareRequest, path: PathBuf, cx: &mut Context<Self>) {
        let Some(sheet) = self.share_sheet.existing().cloned() else {
            return;
        };
        let Some(skill) = sheet.read(cx).skill().cloned() else {
            return;
        };
        let Some(library) = self.link.library_id(cx) else {
            sheet.update(cx, |sheet, cx| {
                sheet.receive_preview(
                    request,
                    Err(SupervisorRequestError::NotOpen.to_string()),
                    cx,
                );
            });
            return;
        };
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .publish_preview(
                &library,
                skill.resource_id,
                path,
                OnChangedThere::Refuse,
                cx,
            );
        cx.spawn(async move |_, cx| {
            let result = read.await.map_err(|failure| failure.to_string());
            sheet.update(cx, |sheet, cx| sheet.receive_preview(request, result, cx));
        })
        .detach();
    }

    pub(crate) fn share_select_marketplace(&self, index: usize, cx: &mut Context<Self>) {
        let preview = self
            .share_sheet
            .existing()
            .and_then(|sheet| sheet.update(cx, |sheet, cx| sheet.select(index, cx)));
        if let Some((request, path)) = preview {
            self.read_share_preview(request, path, cx);
        }
    }

    pub(crate) fn share_toggle_files(&self, cx: &mut Context<Self>) {
        if let Some(sheet) = self.share_sheet.existing().cloned() {
            sheet.update(cx, ShareSheet::toggle_files);
        }
    }

    #[expect(
        clippy::unused_self,
        reason = "the sheet's button handlers share one signature"
    )]
    pub(crate) fn share_choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Self::share_pick_folder(window, cx);
    }

    #[expect(
        clippy::unused_self,
        reason = "the sheet's button handlers share one signature"
    )]
    pub(crate) fn share_start_marketplace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Self::share_pick_folder(window, cx);
    }

    fn share_pick_folder(window: &Window, cx: &Context<Self>) {
        let chosen = choose_folder(cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(folder) = chosen.await else {
                return;
            };
            let Ok(status) = this.update(cx, |_, cx| {
                cx.global::<ApplicationSupervisor>()
                    .handle()
                    .folder_status(folder.clone(), cx)
            }) else {
                return;
            };
            let status: CandidateStatus = status.await;
            let _ = this.update(cx, |this, cx| {
                let preview = this.share_sheet.existing().and_then(|sheet| {
                    sheet.update(cx, |sheet, cx| sheet.add_chosen(folder, status, cx))
                });
                if let Some((request, path)) = preview {
                    this.read_share_preview(request, path, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn share_publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.share_sheet.existing().cloned() else {
            return;
        };
        let Some(skill) = sheet.read(cx).skill().cloned() else {
            return;
        };
        let Some(row) = sheet.update(cx, ShareSheet::begin_publish) else {
            return;
        };
        let supervisor = cx.global::<ApplicationSupervisor>().handle();
        let task = match self.link.library_id(cx) {
            None => Task::ready(Err(not_open())),
            Some(library) if row.status == CandidateStatus::NotAMarketplaceYet => supervisor
                .make_marketplace(&library, skill.resource_id.clone(), row.path.clone(), cx),
            Some(library) => supervisor.publish_skill(
                &library,
                skill.resource_id.clone(),
                row.destination(),
                OnChangedThere::Refuse,
                cx,
            ),
        };
        // The sheet can close while the publish runs: its answer still reaches the Library.
        crate::shell::native_sheet::detach_in_host(window, cx, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let ended = result
                    .as_ref()
                    .map(|published| (skill_folder(published), !published.written.is_empty()));
                if let Some(sheet) = this.share_sheet.existing() {
                    sheet.update(cx, |sheet, cx| {
                        sheet.publish_ended(&row.name, ended, cx);
                    });
                }
                match result {
                    Ok(_) => this.reload_publications(&skill.resource_id, cx),
                    Err(PublishFailure::ChangedThere(_)) => this.open_replace(
                        &ReplaceTarget {
                            resource_id: skill.resource_id.clone(),
                            skill: skill.name.clone(),
                            marketplace: row.name.clone(),
                            clone: row.path.clone(),
                            destination: row.destination(),
                            from_sheet: true,
                            forgets: None,
                        },
                        window,
                        cx,
                    ),
                    Err(_) => {}
                }
            });
        });
    }

    /// Reads `resource_id`'s publications with their states now (git is read, never polled).
    pub(crate) fn load_publications(&self, resource_id: ResourceId, cx: &mut Context<Self>) {
        let request = self.publications.update(cx, |publications, cx| {
            publications.load(resource_id.clone(), cx)
        });
        let publications = self.publications.clone();
        let read = self.link.library_id(cx).map_or_else(
            || Task::ready(Err(SupervisorRequestError::NotOpen)),
            |library| {
                cx.global::<ApplicationSupervisor>()
                    .handle()
                    .publication_states(&library, resource_id, cx)
            },
        );
        cx.spawn(async move |_, cx| {
            let result = read.await.map_err(|error| error.to_string());
            publications.update(cx, |publications, cx| {
                publications.receive(request, result, cx);
            });
        })
        .detach();
    }

    /// Reads them again after a publish, unless the details show another Skill by now.
    fn reload_publications(&self, resource_id: &ResourceId, cx: &mut Context<Self>) {
        if self.publications.read(cx).shows(resource_id) {
            self.load_publications(resource_id.clone(), cx);
        }
    }

    pub(crate) fn publication_action(
        &self,
        skill: SharedSkill,
        clone: PathBuf,
        action: PublicationAction,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let marketplace = clone
            .file_name()
            .map_or_default(|name| name.to_string_lossy().into_owned());
        match action {
            PublicationAction::UpdateItThere => self.publish_to_row(
                skill,
                clone.clone(),
                Destination::Candidate(clone),
                None,
                window,
                cx,
            ),
            PublicationAction::ReplaceWithYours => self.open_replace(
                &ReplaceTarget {
                    resource_id: skill.resource_id,
                    skill: skill.name,
                    marketplace,
                    destination: Destination::Candidate(clone.clone()),
                    clone,
                    from_sheet: false,
                    forgets: None,
                },
                window,
                cx,
            ),
            PublicationAction::ShowInFinder => cx.reveal_path(&clone),
            PublicationAction::Locate => {
                let chosen = choose_folder(cx);
                cx.spawn_in(window, async move |this, cx| {
                    let Some(folder) = chosen.await else {
                        return;
                    };
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.publish_to_row(
                            skill,
                            folder.clone(),
                            Destination::Chosen(folder),
                            Some(clone),
                            window,
                            cx,
                        );
                    });
                })
                .detach();
            }
        }
    }

    fn publish_to_row(
        &self,
        skill: SharedSkill,
        target: PathBuf,
        destination: Destination,
        forgets: Option<PathBuf>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let row = forgets.clone().unwrap_or_else(|| target.clone());
        if !self
            .publications
            .update(cx, |publications, cx| publications.begin(row.clone(), cx))
        {
            return;
        }
        let task = match self.link.library_id(cx) {
            Some(library) => cx.global::<ApplicationSupervisor>().handle().publish_skill(
                &library,
                skill.resource_id.clone(),
                destination.clone(),
                OnChangedThere::Refuse,
                cx,
            ),
            None => Task::ready(Err(not_open())),
        };
        let marketplace = target
            .file_name()
            .map_or_default(|name| name.to_string_lossy().into_owned());
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let failure = match &result {
                    Ok(_) | Err(PublishFailure::ChangedThere(_)) => None,
                    Err(failure) => Some(failure_line(&marketplace, failure)),
                };
                this.publications.update(cx, |publications, cx| {
                    publications.ended(&skill.resource_id, &row, failure, cx);
                });
                match result {
                    Ok(_) => this.forget_then_reload(&skill.resource_id, forgets, cx),
                    Err(PublishFailure::ChangedThere(_)) => this.open_replace(
                        &ReplaceTarget {
                            resource_id: skill.resource_id,
                            skill: skill.name,
                            marketplace,
                            clone: target,
                            destination,
                            from_sheet: false,
                            forgets,
                        },
                        window,
                        cx,
                    ),
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    fn forget_then_reload(
        &self,
        resource_id: &ResourceId,
        forgets: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let (Some(lost), Some(library)) = (forgets, self.link.library_id(cx)) else {
            self.reload_publications(resource_id, cx);
            return;
        };
        let forget = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .forget_publication(&library, resource_id.clone(), lost, cx);
        let resource_id = resource_id.clone();
        cx.spawn(async move |this, cx| {
            if let Err(error) = forget.await {
                tracing::warn!(%error, "could not forget a lost publication");
            }
            let _ = this.update(cx, |this, cx| this.reload_publications(&resource_id, cx));
        })
        .detach();
    }

    fn open_replace(&self, target: &ReplaceTarget, window: &Window, cx: &mut Context<Self>) {
        let title = SharedString::from(changed_title(&target.skill, &target.marketplace));
        let controller = cx.entity();
        let dialog = self.replace_dialog.entity(cx);
        let body = cx.new(|cx| ReplaceDialogView::new(dialog.clone(), controller.downgrade(), cx));
        let dialogs = self.link.sheet_dialogs().clone();
        // Opened first: a sheet that cannot open leaves no dialog or read behind it.
        let opened = crate::shell::sheet_dialogs::open_sheet_dialog(
            self.link.sheet_dialogs(),
            Sheet::Replace,
            move |_| title.clone(),
            window,
            cx,
            move |spec, _, _| {
                let footer_body = body.clone();
                let cancelled = dialog.clone();
                let spec = spec
                    .id("replace-published-sheet")
                    .alert_dialog()
                    .body(move |_, _| body.clone().into_any_element())
                    .footer(move |_, cx| ReplaceDialogView::footer(&footer_body, cx))
                    .on_cancel(move |_, cx| {
                        cancelled.update(cx, ReplaceDialog::close);
                        true
                    })
                    // However it closed, the dialog ends, unless another one opened since.
                    .on_close(move |_, cx| {
                        if dialogs.read(cx).dialog(Sheet::Replace).is_none() {
                            dialog.update(cx, ReplaceDialog::close);
                        }
                    });
                (spec, ())
            },
        );
        if opened.is_err() {
            return;
        }
        let skill_folder = self
            .publications
            .read(cx)
            .of(&target.resource_id)
            .iter()
            .find(|status| status.publication.clone_path == target.clone)
            .map(|status| PathBuf::from(&status.publication.skill_path));
        let dialog = self.replace_dialog.entity(cx);
        let request = dialog.update(cx, |dialog, cx| dialog.open(target.clone(), cx));
        if let Some(library) = self.link.library_id(cx) {
            let read = cx
                .global::<ApplicationSupervisor>()
                .handle()
                .publish_preview(
                    &library,
                    target.resource_id.clone(),
                    target.clone.clone(),
                    OnChangedThere::Replace,
                    cx,
                );
            let dialog = dialog.clone();
            cx.spawn(async move |_, cx| {
                let result = read.await.map_err(|failure| failure.to_string());
                // From the sheet there is no row yet: the Skill's folder is where a bundle puts
                // it, or a plugin of its own.
                let folder = skill_folder.or_else(|| {
                    result.as_ref().ok().and_then(|files| {
                        files
                            .iter()
                            .find(|file| file.ends_with("SKILL.md"))
                            .and_then(|file| file.parent().map(Path::to_path_buf))
                    })
                });
                dialog.update(cx, |dialog, cx| {
                    dialog.receive(request, result, folder.as_deref(), cx);
                });
            })
            .detach();
        } else {
            dialog.update(cx, |dialog, cx| {
                dialog.receive(
                    request,
                    Err(SupervisorRequestError::NotOpen.to_string()),
                    None,
                    cx,
                );
            });
        }
    }

    pub(crate) fn cancel_replace(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.replace_dialog.existing().cloned() {
            dialog.update(cx, ReplaceDialog::close);
        }
        self.link.close_sheet(Sheet::Replace, cx);
    }

    pub(crate) fn replace_with_yours(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.replace_dialog.existing().cloned() else {
            return;
        };
        let Some(target) = dialog.update(cx, ReplaceDialog::begin) else {
            return;
        };
        let task = match self.link.library_id(cx) {
            Some(library) => cx.global::<ApplicationSupervisor>().handle().publish_skill(
                &library,
                target.resource_id.clone(),
                target.destination.clone(),
                OnChangedThere::Replace,
                cx,
            ),
            None => Task::ready(Err(not_open())),
        };
        crate::shell::native_sheet::detach_in_host(window, cx, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, _, cx| match result {
                Ok(published) => {
                    if let Some(dialog) = this.replace_dialog.existing() {
                        dialog.update(cx, ReplaceDialog::close);
                    }
                    this.link.close_sheet(Sheet::Replace, cx);
                    if target.from_sheet
                        && let Some(sheet) = this.share_sheet.existing()
                    {
                        sheet.update(cx, |sheet, cx| {
                            if sheet.begin_publish(cx).is_some() {
                                sheet.publish_ended(
                                    &target.marketplace,
                                    Ok((skill_folder(&published), true)),
                                    cx,
                                );
                            }
                        });
                    }
                    this.forget_then_reload(&target.resource_id, target.forgets.clone(), cx);
                }
                Err(failure) => {
                    let line = failure_line(&target.marketplace, &failure);
                    if let Some(dialog) = this.replace_dialog.existing() {
                        dialog.update(cx, |dialog, cx| dialog.failed(line, cx));
                    }
                }
            });
        });
    }
}

#[cfg(test)]
#[path = "marketplace_publish_controller_tests.rs"]
mod tests;
