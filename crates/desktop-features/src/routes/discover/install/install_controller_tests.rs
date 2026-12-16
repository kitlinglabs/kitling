use super::confirm_mutation;

/// The install lands in the Project its preview was read for: the confirm carries that
/// scope, and the mutation submits exactly it, never the sidebar's selection at confirm
/// time (which the sheet does not read).
#[gpui::test]
fn the_install_lands_in_the_previewed_project(cx: &mut gpui::TestAppContext) {
    use crate::routes::discover::install::install_sheet::tests::{preview, question};
    use crate::routes::discover::install::install_sheet::{
        InstallAnswer, InstallSheet, SheetSubject,
    };
    use domain::trust::ApprovalKind;
    use engine::mutations::LibraryMutation;
    use gpui::AppContext as _;
    let mut previewed = preview();
    previewed.project_id = Some("project-a".into());
    previewed.project_name = Some("app-a".into());
    let sheet = cx.new(|_| InstallSheet::default());
    let confirm = sheet.update(cx, |sheet, cx| {
        sheet.show(SheetSubject::Install(Box::new(previewed.clone())), cx);
        sheet.set_answer(
            question(ApprovalKind::Permissions),
            InstallAnswer::Allow,
            cx,
        );
        sheet.begin_confirm(cx)
    });
    let Some(LibraryMutation::ImportFolder {
        project_id,
        reviewed,
        ..
    }) = confirm.map(confirm_mutation)
    else {
        panic!("a folder install");
    };
    assert_eq!(project_id.as_deref(), Some("project-a"));
    assert_eq!(reviewed.project_id.as_deref(), Some("project-a"));
}

#[test]
fn replace_yours_submits_a_new_version_of_the_taken_skill() {
    use crate::routes::discover::install::install_sheet::SheetConfirm;
    use domain::identifiers::ResourceId;
    use engine::install_preview::ReviewedInstall;
    use engine::mutations::LibraryMutation;
    let mine = ResourceId::try_new("resource-mine").unwrap_or_else(|error| panic!("{error}"));
    let replace = confirm_mutation(SheetConfirm::Install {
        path: "/opened/code-review".into(),
        reviewed: ReviewedInstall::default(),
        replace: Some(mine.clone()),
    });
    assert!(
        matches!(
            &replace,
            LibraryMutation::ReplaceWithFolder { path, resource_id, .. }
                if path == "/opened/code-review" && *resource_id == mine
        ),
        "{replace:?}"
    );
    let keep_both = confirm_mutation(SheetConfirm::Install {
        path: "/opened/code-review".into(),
        reviewed: ReviewedInstall::default(),
        replace: None,
    });
    assert!(
        matches!(keep_both, LibraryMutation::ImportFolder { .. }),
        "{keep_both:?}"
    );
}

fn skill_folder() -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    std::fs::write(
        folder.path().join("SKILL.md"),
        "---\nname: notes\ndescription: Writes notes.\n---\n# Notes\n",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    folder
}

fn ready_install(
    cx: &mut gpui::TestAppContext,
) -> (
    crate::test_harness::TempLibrary,
    tempfile::TempDir,
    gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    &mut gpui::VisualTestContext,
) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let folder = skill_folder();
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.install().clone().update(cx, |flow, cx| {
                flow.open_install_sheet(folder.path(), window, cx);
            });
        });
    });
    settle_library(cx);
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .install_sheet
            .existing()
            .is_some_and(|sheet| sheet.read(cx).can_confirm())),
        "the sheet is not ready to confirm"
    );
    (library, folder, view, cx)
}

fn confirm_install(
    view: &crate::shell::desktop_shell::KitlingDesktop,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) {
    view.library.update(cx, |library, cx| {
        library
            .install()
            .clone()
            .update(cx, |flow, cx| flow.confirm_sheet(window, cx));
        assert!(
            matches!(
                library
                    .install()
                    .clone()
                    .update(cx, |flow, cx| flow.install_sheet.entity(cx))
                    .read(cx)
                    .phase(),
                crate::routes::discover::install::install_sheet::InstallPhase::Busy(_)
            ),
            "the decision was not submitted"
        );
    });
}

fn sheet_phase_is_busy(
    view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    cx: &gpui::VisualTestContext,
) -> bool {
    view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .install()
            .read(cx)
            .install_sheet
            .existing()
            .is_some_and(|sheet| {
                matches!(
                    sheet.read(cx).phase(),
                    crate::routes::discover::install::install_sheet::InstallPhase::Busy(_)
                )
            })
    })
}

fn resource_count(
    view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    cx: &gpui::VisualTestContext,
) -> Option<usize> {
    view.read_with(cx, |view, cx| {
        view.library_route
            .read(cx)
            .model()
            .library_status_read_model
            .as_ref()
            .map(|model| model.resource_count)
    })
}

#[gpui::test]
fn an_install_answered_after_a_reopen_closes_the_sheet(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::settle_library;
    let (_library, _folder, view, cx) = ready_install(cx);
    view.update_in(cx, |view, window, cx| {
        confirm_install(view, window, cx);
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    settle_library(cx);

    assert!(
        !sheet_phase_is_busy(&view, cx),
        "the sheet stayed Busy after its install answered"
    );
    assert!(
        !view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .install_sheet
            .existing()
            .is_some_and(|sheet| sheet.read(cx).is_shown())),
        "the committed install's sheet stayed"
    );
    assert_eq!(crate::test_harness::dialog_layers(cx), 0);
    assert_eq!(resource_count(&view, cx), Some(1));
}

/// The files changed since review, and the answer says so after a re-open: the sheet reads
/// them again rather than staying Busy.
#[gpui::test]
fn an_install_refused_after_a_reopen_reads_the_files_again(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::settle_library;
    let (_library, folder, view, cx) = ready_install(cx);
    std::fs::write(
        folder.path().join("SKILL.md"),
        "---\nname: notes\ndescription: Changed.\n---\n# Changed\n",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    view.update_in(cx, |view, window, cx| {
        confirm_install(view, window, cx);
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    settle_library(cx);

    assert!(
        !sheet_phase_is_busy(&view, cx),
        "the sheet stayed Busy after its install answered"
    );
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .install_sheet
            .existing()
            .is_some_and(|sheet| sheet.read(cx).is_shown())),
        "the refused install closed its sheet"
    );
    assert_eq!(resource_count(&view, cx), Some(0));
}

#[gpui::test]
fn an_install_answered_after_a_switch_does_not_reach_the_new_library(
    cx: &mut gpui::TestAppContext,
) {
    use crate::test_harness::{TempLibrary, settle_library};
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _folder, view, cx) = ready_install(cx);
    view.update_in(cx, |view, window, cx| {
        confirm_install(view, window, cx);
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);

    assert!(
        !view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .install_sheet
            .existing()
            .is_some_and(|sheet| sheet.read(cx).is_shown())),
        "the old Library's sheet stayed over the new one"
    );
    assert_eq!(crate::test_harness::dialog_layers(cx), 0);
    assert_eq!(resource_count(&view, cx), Some(0));
}

// A switch with the sheet open or its read in flight.

fn sheet_shown(
    view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    cx: &gpui::VisualTestContext,
) -> bool {
    view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .install()
            .read(cx)
            .install_sheet
            .existing()
            .is_some_and(|sheet| sheet.read(cx).is_shown())
    })
}

fn press_confirm(
    view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    cx: &mut gpui::VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library
                .install()
                .clone()
                .update(cx, |flow, cx| flow.confirm_sheet(window, cx));
        });
    });
    crate::test_harness::settle_library(cx);
}

#[gpui::test]
fn a_sheet_open_at_a_switch_to_a_twin_installs_nothing(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::settle_library;
    let (library, _folder, view, cx) = ready_install(cx);
    let twin = library.twin().unwrap_or_else(|error| panic!("{error}"));
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(twin.path(), window, cx);
    });
    settle_library(cx);
    press_confirm(&view, cx);

    assert_eq!(
        resource_count(&view, cx),
        Some(0),
        "the old Library's sheet installed into the twin"
    );
    assert!(!sheet_shown(&view, cx), "the sheet stayed");
    assert_eq!(crate::test_harness::dialog_layers(cx), 0);
}

#[gpui::test]
fn a_sheet_open_at_a_switch_leaves_no_failure_line(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _folder, view, cx) = ready_install(cx);
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    press_confirm(&view, cx);

    assert!(
        !sheet_shown(&view, cx),
        "the old Library's sheet stayed over the new one"
    );
    assert_eq!(crate::test_harness::dialog_layers(cx), 0);
    assert_eq!(resource_count(&view, cx), Some(0));
}

#[gpui::test]
fn a_read_answered_after_a_switch_shows_nothing(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let folder = skill_folder();
    let (view, cx) = open_library(cx, &library);
    let read = view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.install().clone().update(cx, |flow, cx| {
                flow.open_install_sheet(folder.path(), window, cx);
            });
            library
                .install()
                .clone()
                .update(cx, |flow, cx| flow.install_sheet.entity(cx))
                .read(cx)
                .read_token()
        })
    });
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    assert!(
        read.is_cancelled(),
        "the old Library's read was left running"
    );
    settle_library(cx);

    assert!(!sheet_shown(&view, cx), "the old read's sheet stayed");
    assert_eq!(crate::test_harness::dialog_layers(cx), 0);
}

#[gpui::test]
fn a_read_of_the_old_library_does_not_fill_the_new_librarys_sheet(cx: &mut gpui::TestAppContext) {
    use crate::routes::discover::install::install_sheet::{InstallPhase, SheetSource};
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let folder = skill_folder();
    let (view, cx) = open_library(cx, &library);
    let twin = library.twin().unwrap_or_else(|error| panic!("{error}"));
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.install().clone().update(cx, |flow, cx| {
                flow.open_install_sheet(folder.path(), window, cx);
            });
        });
        view.switch_to_library(twin.path(), window, cx);
        let source = SheetSource::Folder(folder.path().to_string_lossy().into_owned());
        view.library
            .update(cx, |library, cx| {
                library
                    .install()
                    .clone()
                    .update(cx, |flow, cx| flow.install_sheet.entity(cx))
            })
            .update(cx, |sheet, cx| sheet.begin_loading(source, None, cx));
    });
    settle_library(cx);

    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .install_sheet
            .existing()
            .is_some_and(|sheet| matches!(
                sheet.read(cx).phase(),
                InstallPhase::Loading(_)
            ))),
        "the old Library's read filled the new Library's sheet"
    );
}

/// Escape stops a git source's fetch, and the sheet opens again on the same source. The
/// stopped fetch's answer lands while the new read runs: it must not fail the new sheet.
#[gpui::test]
fn a_stopped_read_does_not_fail_the_sheet_reopened_on_its_source(cx: &mut gpui::TestAppContext) {
    use crate::routes::discover::install::install_sheet::{InstallPhase, SheetSource};
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    cx.update(|_, cx| {
        desktop_app::supervisor::sources::GitService::install(Some(cache.path()), cx);
    });
    // Escape stops the read before its answer can fill the sheet.
    let source = SheetSource::Folder(cache.path().join("missing").display().to_string());
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library
                .install()
                .clone()
                .update(cx, |flow, cx| flow.open_sheet(&source, None, window, cx));
            library
                .install()
                .clone()
                .update(cx, |flow, cx| flow.dismiss_install(window, cx));
            // The sheet open again on the same source, its own read not yet asked.
            library
                .install()
                .clone()
                .update(cx, |flow, cx| flow.install_sheet.entity(cx))
                .update(cx, |sheet, cx| {
                    sheet.begin_loading(source.clone(), None, cx);
                });
        });
    });
    settle_library(cx);

    let phase = view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .install()
            .read(cx)
            .install_sheet
            .existing()
            .map_or(InstallPhase::Closed, |sheet| sheet.read(cx).phase().clone())
    });
    assert!(
        matches!(phase, InstallPhase::Loading(_)),
        "the stopped read's answer reached the reopened sheet: {phase:?}"
    );
}

#[gpui::test]
fn an_install_sheet_ended_under_another_dialog_leaves_no_empty_dialog(
    cx: &mut gpui::TestAppContext,
) {
    use crate::test_harness::{TempLibrary, dialog_layers, settle_library};
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _folder, view, cx) = ready_install(cx);
    // Focus events reach only an active window.
    cx.update(|window, _| window.activate_window());
    let focus_in_other = cx.update(|window, cx| {
        use gpui::{InteractiveElement as _, ParentElement as _};
        gpui_component::WindowExt::open_dialog(window, cx, |dialog, _, _| {
            dialog
                .title("Other")
                .child(gpui::div().debug_selector(|| "other-dialog".into()))
        });
        window.focused(cx)
    });
    settle_library(cx);
    // Focus is in the dialog on top, as when the user works in it.
    cx.update(|window, cx| {
        if let Some(focus) = &focus_in_other {
            focus.focus(window, cx);
        }
    });
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 2, "the other dialog did not open");
    let other_shown = |cx: &mut gpui::VisualTestContext| cx.debug_bounds("other-dialog").is_some();
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    assert!(
        other_shown(cx),
        "the switch closed the dialog over the Install sheet"
    );
    assert_eq!(
        dialog_layers(cx),
        1,
        "the switch did not end the Install sheet"
    );
    // The other dialog's own Cancel.
    cx.update(gpui_component::WindowExt::close_dialog);
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 0, "an empty Install dialog stayed");
}

#[gpui::test]
fn a_read_answered_after_a_reopen_still_fills_the_sheet(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let folder = skill_folder();
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.install().clone().update(cx, |flow, cx| {
                flow.open_install_sheet(folder.path(), window, cx);
            });
            library.open_library(window, cx);
        });
    });
    settle_library(cx);

    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .install()
            .read(cx)
            .install_sheet
            .existing()
            .is_some_and(|sheet| sheet.read(cx).can_confirm())),
        "the read did not answer across a re-open"
    );
}

#[gpui::test]
fn an_old_decision_does_not_end_the_new_librarys_decision(cx: &mut gpui::TestAppContext) {
    use crate::routes::discover::install::install_sheet::tests::{preview, question};
    use crate::routes::discover::install::install_sheet::{InstallAnswer, SheetSubject};
    use crate::test_harness::{TempLibrary, settle_library};
    use domain::trust::ApprovalKind;
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _folder, view, cx) = ready_install(cx);
    view.update_in(cx, |view, window, cx| {
        confirm_install(view, window, cx);
        view.switch_to_library(other.path(), window, cx);
        view.library.update(cx, |library, cx| {
            library
                .install()
                .clone()
                .update(cx, |flow, cx| flow.install_sheet.entity(cx))
                .update(cx, |sheet, cx| {
                    sheet.show(SheetSubject::Install(Box::new(preview())), cx);
                    sheet.set_answer(
                        question(ApprovalKind::Permissions),
                        InstallAnswer::Allow,
                        cx,
                    );
                    assert!(sheet.begin_confirm(cx).is_some());
                });
            library
                .install()
                .clone()
                .update(cx, |flow, cx| flow.open_install_dialog(window, cx))
                .unwrap_or_else(|error| panic!("open the install sheet: {error}"));
        });
    });
    settle_library(cx);

    assert!(
        sheet_phase_is_busy(&view, cx),
        "the old decision ended the new Library's"
    );
    assert_eq!(
        crate::test_harness::dialog_layers(cx),
        1,
        "the old decision closed the new Library's sheet"
    );
}

fn previewed_project(
    view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    cx: &gpui::VisualTestContext,
) -> Option<String> {
    view.read_with(cx, |view, cx| {
        match view
            .library
            .read(cx)
            .install()
            .read(cx)
            .install_sheet
            .existing()
            .unwrap_or_else(|| panic!("install sheet was never opened"))
            .read(cx)
            .phase()
        {
            crate::routes::discover::install::install_sheet::InstallPhase::Ready {
                subject,
                ..
            } => subject
                .install_preview()
                .and_then(|preview| preview.project_id.clone()),
            phase => panic!("the sheet is not ready: {phase:?}"),
        }
    })
}

#[gpui::test]
fn the_sheet_installs_where_its_place_menu_says(cx: &mut gpui::TestAppContext) {
    use crate::routes::discover::install::install_sheet::InstallPlace;
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    // Projects are added to an initialized Library, as after setup.
    library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let project = root.path().join("comfy-app");
    std::fs::create_dir_all(&project).unwrap_or_else(|error| panic!("{error}"));
    let folder = skill_folder();
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.add_project_from_path(&project, window, cx);
        });
    });
    settle_library(cx);
    // The add answers after the write lane's debounce.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    settle_library(cx);
    let project_id = view
        .read_with(cx, |view, cx| {
            view.library_route
                .read(cx)
                .model()
                .projects
                .first()
                .cloned()
        })
        .unwrap_or_else(|| panic!("the project was not added"))
        .id;
    // Only a trusted Project takes installs, so the menu offers only those.
    view.update_in(cx, |view, window, cx| {
        view.show_project(project_id.clone(), window, cx);
        view.library
            .update(cx, |library, cx| library.review_project_trust(window, cx));
    });
    settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.trust_project(window, cx));
    });
    settle_library(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    settle_library(cx);
    // Discover and folders install Library-wide; the page left the Project.
    view.update_in(cx, |view, window, cx| {
        view.show_skills(&crate::actions::ShowSkills, window, cx);
        view.library.update(cx, |library, cx| {
            library.install().clone().update(cx, |flow, cx| {
                flow.open_install_sheet(folder.path(), window, cx);
            });
        });
    });
    settle_library(cx);
    assert_eq!(previewed_project(&view, cx), None);
    assert_eq!(
        crate::test_harness::label_of("install-place", cx).as_deref(),
        Some("Installs to All projects. Change where it goes")
    );

    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.install().clone().update(cx, |flow, cx| {
                flow.choose_install_place(InstallPlace::Project(project_id.clone()), window, cx);
            });
        });
    });
    settle_library(cx);
    assert_eq!(previewed_project(&view, cx), Some(project_id));

    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.install().clone().update(cx, |flow, cx| {
                flow.choose_install_place(InstallPlace::AllProjects, window, cx);
            });
        });
    });
    settle_library(cx);
    assert_eq!(previewed_project(&view, cx), None);
}

/// A command-line install request whose reviewed digest does not parse fails closed: it opens
/// nothing, rather than a sheet with no digest that could never tell the folder changed.
#[test]
fn a_trust_request_with_a_malformed_digest_opens_nothing() {
    use super::trust_request_opening;
    use crate::routes::discover::install::install_sheet::SheetSource;
    use protocol::request::{InstallReview, Request};
    let request = |digest: &str| {
        serde_json::to_string(&Request::ResourceImport {
            path: "/skills/demo".into(),
            review: Some(InstallReview {
                digest: digest.into(),
                allow: Vec::new(),
                deny: Vec::new(),
                skip_targets: Vec::new(),
            }),
        })
        .unwrap_or_else(|error| panic!("serializes: {error}"))
    };
    assert!(trust_request_opening("request-1", &request("")).is_none());
    let Some((source, opened)) = trust_request_opening("request-1", &request("policy-digest"))
    else {
        panic!("a well-formed request opens");
    };
    assert!(matches!(source, SheetSource::Folder(path) if path == "/skills/demo"));
    assert_eq!(
        opened
            .digest
            .as_ref()
            .map(domain::identifiers::BundleDigest::as_str),
        Some("policy-digest")
    );
}

/// A delivery choice the Library refuses tells the person: Use Kitling's version on a copy no
/// longer listed ends in one error notification, never only a log line.
#[gpui::test]
fn a_refused_delivery_choice_shows_an_error_notification(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    settle_library(cx);
    let notices = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| gpui_component::WindowExt::notifications(window, cx).len())
    };
    let before = notices(cx);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.install().clone().update(cx, |flow, cx| {
                flow.submit_target_choice(
                    engine::mutations::LibraryMutation::SyncCopies {
                        resource_id: desktop_app::test_id("resource-1"),
                        target_ids: vec!["codex:user:user".into()],
                    },
                    window,
                    cx,
                );
            });
        });
    });
    settle_library(cx);
    assert_eq!(notices(cx), before + 1, "the refusal is shown");
}

/// A zip that launched the app before its Library attached waits for it, then opens once: the
/// first zip waiting is the one the Install sheet reads, and nothing is left waiting.
#[gpui::test]
fn a_launched_archive_opens_once_the_library_attaches(cx: &mut gpui::TestAppContext) {
    use crate::routes::discover::install::install_sheet::SheetSource;
    use crate::test_harness::{TempLibrary, open_library_unsettled, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library_unsettled(cx, library.path(), |_| {});
    let controller = view.read_with(cx, |view, _| view.library.clone());
    let install = controller.read_with(cx, |controller, _| controller.install().clone());
    let first = library.path().join("First.zip");
    cx.update(|window, cx| {
        install.update(cx, |flow, cx| {
            assert!(
                flow.link.session().read(cx).subscription().is_none(),
                "the Library has not attached yet"
            );
            flow.open_archive_sheet(&first, window, cx);
            flow.open_archive_sheet(&library.path().join("Second.zip"), window, cx);
        });
    });
    settle_library(cx);
    install.read_with(cx, |flow, cx| {
        assert!(flow.waiting_archive.is_none(), "nothing is left waiting");
        let sheet = flow
            .install_sheet
            .existing()
            .unwrap_or_else(|| panic!("the Install sheet opened"));
        assert_eq!(
            sheet.read(cx).source(),
            Some(SheetSource::Archive {
                path: first.to_string_lossy().into_owned(),
            })
        );
    });
}
