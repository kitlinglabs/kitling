//! Share on a Skill (docs/marketplace-publishing-plan.md, Desktop): Export a copy, or Add to a
//! marketplace, which writes the Skill into the user's clone of a marketplace repository; the
//! user commits and pushes it. Also the Skill's Marketplace rows: Update it there, Replace with
//! yours (after the changed-there dialog), and Locate. Every outcome shows in the sheet, the
//! dialog, or under the row, never as a toast.

use super::LibrarySessionController;
use crate::routes::library::publications::{
    PublicationAction, Publications, ReplaceDialog, ReplaceTarget,
};
use crate::routes::library::share_sheet::{
    CHOOSE, ShareRequest, ShareSheet, ShareStep, SharedSkill, changed_title, export_file_name,
    failure_line, with_export_extension,
};
use crate::routes::library::share_sheet_view::{ReplaceDialogView, ShareSheetView, SheetPart};
use crate::routes::library::sheet_dialogs::Sheet;
use desktop_app::supervisor::{ApplicationSupervisor, SupervisorRequestError};
use domain::identifiers::ResourceId;
use engine::publication::OnChangedThere;
use gpui::{App, AppContext as _, Context, Focusable as _, Task, Window};
use gpui_component::WindowExt as _;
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

/// Asks where to save a file named `name` (or, in the verify sandbox, takes its answer).
fn choose_save_path(name: &str, cx: &App) -> Task<Option<PathBuf>> {
    if let Some(answer) = crate::features::library_file::panel_answer(cx) {
        return Task::ready(Some(answer));
    }
    let folder = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let chosen = cx.prompt_for_new_path(&folder, Some(name));
    cx.background_spawn(async move { chosen.await.ok()?.ok()? })
}

/// The Skill's folder in the clone, from a publish.
fn skill_folder(published: &Published) -> PathBuf {
    published
        .publication
        .clone_path
        .join(&published.publication.skill_path)
}

impl LibrarySessionController {
    pub(crate) const fn publications(&self) -> &gpui::Entity<Publications> {
        &self.publications
    }

    /// Share on a Skill: opens the sheet on Export a copy or Add to a marketplace.
    pub(crate) fn open_share(
        &self,
        skill: SharedSkill,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet_open(cx) {
            return;
        }
        self.share_sheet
            .update(cx, |sheet, cx| sheet.open(skill, cx));
        self.show_share_sheet(window, cx);
    }

    fn show_share_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let controller = cx.entity();
        let sheet = self.share_sheet.clone();
        let body = cx.new(|cx| {
            ShareSheetView::new(SheetPart::Body, sheet.clone(), controller.downgrade(), cx)
        });
        let footer = cx.new(|cx| {
            ShareSheetView::new(SheetPart::Footer, sheet.clone(), controller.downgrade(), cx)
        });
        let focus = body.read(cx).focus_handle(cx);
        let title = sheet.clone();
        super::open_sheet_dialog(
            self.sheet_dialogs(),
            Sheet::Share,
            window,
            cx,
            body,
            footer.into(),
            move |cx| title.read(cx).title().into(),
            move |window, cx| {
                controller.update(cx, |this, cx| this.share_return(window, cx));
                false
            },
            move |_, cx| {
                // A publish that runs still ends; only the sheet goes.
                sheet.update(cx, ShareSheet::close);
                true
            },
        );
        focus.focus(window, cx);
    }

    /// Return in the sheet: the step's primary action.
    fn share_return(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.share_sheet.read(cx).step() {
            ShareStep::Marketplace(_) => self.share_publish(window, cx),
            ShareStep::Exported(_) | ShareStep::Added { .. } => self.cancel_share(window, cx),
            _ => {}
        }
    }

    /// Cancel or Done: closes the sheet.
    pub(crate) fn cancel_share(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.share_sheet.update(cx, ShareSheet::close);
        self.close_sheet(Sheet::Share, window, cx);
    }

    /// Show in Finder on a Done step: the Skill's folder in the marketplace, or the saved copy.
    pub(crate) fn share_show_in_finder(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let path = match self.share_sheet.read(cx).step() {
            ShareStep::Exported(path) | ShareStep::Added { folder: path, .. } => path.clone(),
            _ => return,
        };
        cx.reveal_path(&path);
    }

    /// Export a copy: asks where, then saves the Skill's folder there as one archive.
    pub(crate) fn share_export_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(skill) = self.share_sheet.read(cx).skill().cloned() else {
            return;
        };
        let chosen = choose_save_path(&export_file_name(&skill.slug), cx);
        let library = self.library_id();
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = chosen.await else {
                return;
            };
            let path = with_export_extension(path);
            let Ok(Some(task)) = this.update(cx, |this, cx| {
                this.share_sheet.update(cx, ShareSheet::exporting);
                let library = library?;
                Some(
                    cx.global::<ApplicationSupervisor>()
                        .handle()
                        .export_skill_copy(&library, skill.resource_id.clone(), path.clone(), cx),
                )
            }) else {
                let _ = this.update(cx, |this, cx| {
                    this.share_sheet.update(cx, |sheet, cx| {
                        sheet.export_ended(Err(not_open().to_string()), cx);
                    });
                });
                return;
            };
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.share_sheet.update(cx, |sheet, cx| {
                    sheet.export_ended(
                        result.map(|()| path).map_err(|failure| failure.to_string()),
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    /// Add to a marketplace (or Try again): the marketplace step, reading its candidates.
    pub(crate) fn share_show_marketplaces(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.share_sheet.read(cx).skill().is_none() {
            return;
        }
        let request = self.share_sheet.update(cx, ShareSheet::show_marketplace);
        let sheet = self.share_sheet.clone();
        let read = self.library_id().map_or_else(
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

    /// Reads what publishing into `path` writes, for the selected row.
    fn read_share_preview(&self, request: ShareRequest, path: PathBuf, cx: &mut Context<Self>) {
        let Some(skill) = self.share_sheet.read(cx).skill().cloned() else {
            return;
        };
        let sheet = self.share_sheet.clone();
        let Some(library) = self.library_id() else {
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

    /// A radio row was chosen.
    pub(crate) fn share_select_marketplace(&self, index: usize, cx: &mut Context<Self>) {
        if let Some((request, path)) = self
            .share_sheet
            .update(cx, |sheet, cx| sheet.select(index, cx))
        {
            self.read_share_preview(request, path, cx);
        }
    }

    pub(crate) fn share_toggle_files(&self, cx: &mut Context<Self>) {
        self.share_sheet.update(cx, ShareSheet::toggle_files);
    }

    /// Choose another folder: a folder the user picks joins the list as their choice.
    #[expect(
        clippy::unused_self,
        reason = "the sheet's button handlers share one signature"
    )]
    pub(crate) fn share_choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Self::share_pick_folder(window, cx);
    }

    /// Start a new marketplace: the folder picker, where New Folder makes an empty one; an
    /// empty folder is then offered as Make it a marketplace.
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
                if let Some((request, path)) = this
                    .share_sheet
                    .update(cx, |sheet, cx| sheet.add_chosen(folder, status, cx))
                {
                    this.read_share_preview(request, path, cx);
                }
            });
        })
        .detach();
    }

    /// Add to <name>, or Make it a marketplace: publishes the Skill into the selected row. A
    /// folder changed there asks first (the changed-there dialog over the sheet).
    pub(crate) fn share_publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(skill) = self.share_sheet.read(cx).skill().cloned() else {
            return;
        };
        let Some(row) = self.share_sheet.update(cx, ShareSheet::begin_publish) else {
            return;
        };
        let supervisor = cx.global::<ApplicationSupervisor>().handle();
        let task = match self.library_id() {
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
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let ended = result
                    .as_ref()
                    .map(|published| (skill_folder(published), !published.written.is_empty()));
                this.share_sheet.update(cx, |sheet, cx| {
                    sheet.publish_ended(&row.name, ended, cx);
                });
                match result {
                    Ok(_) => this.load_publications(skill.resource_id.clone(), cx),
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
        })
        .detach();
    }

    // -----------------------------------------------------------------------------------------
    // The Skill's Marketplace rows
    // -----------------------------------------------------------------------------------------

    /// Reads `resource_id`'s publications with their states now (git is read, never polled).
    pub(crate) fn load_publications(&self, resource_id: ResourceId, cx: &mut Context<Self>) {
        let request = self.publications.update(cx, |publications, cx| {
            publications.load(resource_id.clone(), cx)
        });
        let publications = self.publications.clone();
        let read = self.library_id().map_or_else(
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

    /// A Marketplace row's action (or More actions → Update in <name>) for the publication of
    /// `skill` in `clone`.
    pub(crate) fn publication_action(
        &self,
        skill: SharedSkill,
        clone: PathBuf,
        action: PublicationAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let marketplace = clone
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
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

    /// Publishes into `target` from a Marketplace row whose clone is `row` (Locate names the
    /// clone found, and `forgets` the one that was lost once it is published there).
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
        let task = match self.library_id() {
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
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let failure = match &result {
                    Ok(_) | Err(PublishFailure::ChangedThere(_)) => None,
                    Err(failure) => Some(failure_line(&marketplace, failure)),
                };
                this.publications
                    .update(cx, |publications, cx| publications.ended(&row, failure, cx));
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

    /// Forgets the lost clone `forgets` (Locate found the Skill elsewhere), then reads the rows.
    fn forget_then_reload(
        &self,
        resource_id: &ResourceId,
        forgets: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let (Some(lost), Some(library)) = (forgets, self.library_id()) else {
            self.load_publications(resource_id.clone(), cx);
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
            let _ = this.update(cx, |this, cx| this.load_publications(resource_id, cx));
        })
        .detach();
    }

    // -----------------------------------------------------------------------------------------
    // The changed-there dialog
    // -----------------------------------------------------------------------------------------

    /// Opens the changed-there dialog for `target`, reading what differs.
    fn open_replace(&self, target: &ReplaceTarget, window: &mut Window, cx: &mut Context<Self>) {
        let title = changed_title(&target.skill, &target.marketplace);
        let skill_folder = self
            .publications
            .read(cx)
            .of(&target.resource_id)
            .iter()
            .find(|status| status.publication.clone_path == target.clone)
            .map(|status| PathBuf::from(&status.publication.skill_path));
        let request = self
            .replace_dialog
            .update(cx, |dialog, cx| dialog.open(target.clone(), cx));
        if let Some(library) = self.library_id() {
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
            let dialog = self.replace_dialog.clone();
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
            self.replace_dialog.update(cx, |dialog, cx| {
                dialog.receive(
                    request,
                    Err(SupervisorRequestError::NotOpen.to_string()),
                    None,
                    cx,
                );
            });
        }
        let controller = cx.entity();
        let body = cx.new(|cx| {
            ReplaceDialogView::new(self.replace_dialog.clone(), controller.downgrade(), cx)
        });
        let dialogs = self.sheet_dialogs().clone();
        let on_cancel = super::tracked_cancel(&dialogs, {
            let dialog = self.replace_dialog.clone();
            move |_: &mut Window, cx: &mut App| {
                dialog.update(cx, ReplaceDialog::close);
                true
            }
        });
        let slot = on_cancel.dialog().clone();
        let on_cancel = std::rc::Rc::new(on_cancel);
        window.open_alert_dialog(cx, move |alert, _, _| {
            use gpui::{ParentElement as _, Styled as _};
            let cancel = on_cancel.clone();
            alert
                .title(title.clone())
                .accessibility_label(title.clone())
                .w(gpui::px(super::SHEET_WIDTH))
                .child(body.clone())
                .footer(gpui::div())
                .on_cancel(move |_, window, cx| cancel.call(window, cx))
        });
        super::track_dialog(&dialogs, Sheet::Replace, &slot, window, cx);
    }

    /// Cancel in the changed-there dialog: nothing is written.
    pub(crate) fn cancel_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_dialog.update(cx, ReplaceDialog::close);
        self.close_sheet(Sheet::Replace, window, cx);
    }

    /// Replace with yours: the folder there becomes the Skill's files.
    pub(crate) fn replace_with_yours(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.replace_dialog.update(cx, ReplaceDialog::begin) else {
            return;
        };
        let task = match self.library_id() {
            Some(library) => cx.global::<ApplicationSupervisor>().handle().publish_skill(
                &library,
                target.resource_id.clone(),
                target.destination.clone(),
                OnChangedThere::Replace,
                cx,
            ),
            None => Task::ready(Err(not_open())),
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(published) => {
                    this.replace_dialog.update(cx, ReplaceDialog::close);
                    this.close_sheet(Sheet::Replace, window, cx);
                    if target.from_sheet {
                        this.share_sheet.update(cx, |sheet, cx| {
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
                    this.replace_dialog
                        .update(cx, |dialog, cx| dialog.failed(line, cx));
                }
            });
        })
        .detach();
    }
}

// ---------------------------------------------------------------------------------------------
// New skills in a followed source
// ---------------------------------------------------------------------------------------------

impl LibrarySessionController {
    /// Add on "2 new skills in team-plugins": installs them into the source, taking the update
    /// that brought them first. A failure says so on the source's line; nothing changed.
    pub(crate) fn add_new_members(
        &self,
        source_id: &domain::identifiers::UpstreamSourceId,
        cx: &mut Context<Self>,
    ) {
        use crate::routes::library::sources_state::SourceActionFailure;
        let Some(paths) = self.new_members_of(source_id, cx) else {
            return;
        };
        let (Some(library), true) = (
            self.library_id(),
            self.sources
                .update(cx, |sources, cx| sources.begin_update(source_id, cx)),
        ) else {
            return;
        };
        let add = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .add_new_members(
                &library,
                desktop_app::supervisor::sources::SourceAccess::of_app(self.data_root.clone(), cx),
                source_id.clone(),
                paths,
                cx,
            );
        let source_id = source_id.clone();
        cx.spawn(async move |this, cx| {
            let result = add.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = &result {
                    tracing::warn!(%error, "could not add a source's new skills");
                }
                let failed = result
                    .is_err()
                    .then_some(SourceActionFailure::AddNewMembers);
                this.sources.update(cx, |sources, cx| {
                    sources.new_members_ended(source_id, failed, cx);
                });
                this.refresh_sources(cx);
            });
        })
        .detach();
    }

    /// Skip on a source's new skills: they are never offered again on this machine.
    pub(crate) fn skip_new_members(
        &self,
        source_id: &domain::identifiers::UpstreamSourceId,
        cx: &mut Context<Self>,
    ) {
        use crate::routes::library::sources_state::SourceActionFailure;
        let Some(paths) = self.new_members_of(source_id, cx) else {
            return;
        };
        let (Some(library), true) = (
            self.library_id(),
            self.sources
                .update(cx, |sources, cx| sources.begin_update(source_id, cx)),
        ) else {
            return;
        };
        let skip = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .record_update_check(
                &library,
                source_id.clone(),
                engine::upstream::UpdateCheckWrite::SkipNewMembers { paths },
                cx,
            );
        let source_id = source_id.clone();
        cx.spawn(async move |this, cx| {
            let result = skip.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = &result {
                    tracing::warn!(%error, "could not skip a source's new skills");
                }
                let failed = result
                    .is_err()
                    .then_some(SourceActionFailure::SkipNewMembers);
                this.sources.update(cx, |sources, cx| {
                    sources.new_members_ended(source_id, failed, cx);
                });
                this.refresh_sources(cx);
            });
        })
        .detach();
    }

    /// The new members `source_id` offers now, if any.
    fn new_members_of(
        &self,
        source_id: &domain::identifiers::UpstreamSourceId,
        cx: &App,
    ) -> Option<Vec<Option<domain::upstream::UpstreamPath>>> {
        let sources = self.sources.read(cx);
        let paths = sources.status(source_id)?.new_members().to_vec();
        (!paths.is_empty()).then_some(paths)
    }
}
