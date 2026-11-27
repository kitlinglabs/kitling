use super::super::super::project_trust::ProjectTrustPhase;
use super::TrustProjectRef;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{TempLibrary, open_library, settle_library};
use gpui::{Entity, VisualTestContext};

/// A project in a Library, selected, with its trust sheet ready to grant.
fn ready_trust(
    cx: &mut gpui::TestAppContext,
) -> (
    TempLibrary,
    tempfile::TempDir,
    Entity<KitlingDesktop>,
    &mut VisualTestContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let project = root.path().join("comfy-app");
    std::fs::create_dir_all(&project).unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.add_project_from_path(&project, window, cx);
        });
    });
    settle_library(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.review_project_trust(window, cx));
    });
    settle_library(cx);
    assert!(
        matches!(phase(&view, cx), ProjectTrustPhase::Ready { .. }),
        "the sheet is not ready to grant: {:?}",
        phase(&view, cx)
    );
    (library, root, view, cx)
}

fn phase(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> ProjectTrustPhase {
    view.read_with(cx, |view, cx| {
        view.library.read(cx).project_trust.read(cx).phase().clone()
    })
}

fn grant(view: &KitlingDesktop, window: &mut gpui::Window, cx: &mut gpui::App) {
    view.library.update(cx, |library, cx| {
        library.trust_project(window, cx);
        assert!(
            matches!(
                library.project_trust.read(cx).phase(),
                ProjectTrustPhase::Trusting(_)
            ),
            "the grant was not submitted"
        );
    });
}

/// The grant committed across a re-open: the sheet closes as after any grant, and no dialog
/// stays that nothing can close.
#[gpui::test]
fn a_trust_grant_answered_after_a_reopen_closes_the_sheet(cx: &mut gpui::TestAppContext) {
    let (_library, _root, view, cx) = ready_trust(cx);
    view.update_in(cx, |view, window, cx| {
        grant(view, window, cx);
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    settle_library(cx);

    assert!(
        matches!(phase(&view, cx), ProjectTrustPhase::Closed),
        "the sheet did not end after its grant answered"
    );
    assert!(!cx.update(gpui_component::WindowExt::has_active_dialog));
}

/// The grant's Library is gone from the window. The sheet ends and closes, offering no Retry
/// that would send the old grant to the new Library, and the new catalog stays its own.
#[gpui::test]
fn a_trust_grant_answered_after_a_switch_does_not_reach_the_new_library(
    cx: &mut gpui::TestAppContext,
) {
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _root, view, cx) = ready_trust(cx);
    view.update_in(cx, |view, window, cx| {
        grant(view, window, cx);
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);

    assert!(
        matches!(phase(&view, cx), ProjectTrustPhase::Closed),
        "the old Library's sheet stayed over the new one"
    );
    assert!(!cx.update(gpui_component::WindowExt::has_active_dialog));
    assert_eq!(
        view.read_with(cx, |view, cx| {
            view.library_route.read(cx).model().projects.len()
        }),
        0,
        "the new Library lists the old Library's project"
    );
}

// A switch and the sheets: nothing of the old Library is asked over the new one.

/// What a Project's project id and name are in its sheet, once it is `Ready`.
fn shown_project(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> TrustProjectRef {
    view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .project_trust
            .read(cx)
            .project()
            .unwrap_or_else(|| panic!("the sheet is about no project"))
    })
}

/// Whether the open Library's status says `project` is trusted, read again from the Library.
fn trusted_after_reopening(
    view: &Entity<KitlingDesktop>,
    project: &str,
    cx: &mut VisualTestContext,
) -> bool {
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    settle_library(cx);
    view.read_with(cx, |view, cx| {
        view.library_route
            .read(cx)
            .model()
            .library_status_read_model
            .as_ref()
            .and_then(|status| status.projects.iter().find(|summary| summary.id == project))
            .unwrap_or_else(|| panic!("the open Library does not list the project"))
            .trusted
    })
}

fn has_dialog(cx: &mut VisualTestContext) -> bool {
    cx.update(gpui_component::WindowExt::has_active_dialog)
}

/// What pressing Trust in the sheet does, whatever the sheet still shows.
fn press_trust(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.trust_project(window, cx));
    });
    settle_library(cx);
}

/// Adds a project holding `.claude/skills/deploy` with a script to `library` and adopts it, the
/// way a source scan does, against a fixture home. Returns the project's reference.
fn adopt_project_with_a_script(
    library: &TempLibrary,
    folder: &std::path::Path,
    home: &std::path::Path,
) -> Result<TrustProjectRef, Box<dyn std::error::Error>> {
    use engine::commands::{CommandResult, LibraryCommand};
    use engine::mutations::{LibraryMutation, MutationOutcome};
    let skill = folder.join(".claude/skills/deploy");
    std::fs::create_dir_all(skill.join("scripts"))?;
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: deploy\ndescription: Deploy the app\n---\n\n# Deploy\n",
    )?;
    let script = skill.join("scripts/run.sh");
    std::fs::write(&script, "#!/bin/sh\necho deploy\n")?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::create_dir_all(home.join(".claude"))?;
    let coordinator = engine::coordinator::LibraryCoordinator::new(
        engine::ids::LibraryId::from_u128(1),
        library_backend::SqliteLibraryBackend::new(
            library.path(),
            harnesses::inventory::HarnessEnvironment::for_home(home),
        ),
        engine::config::CoordinatorConfig::default(),
    );
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AddProject {
            input: domain::inputs::AddProjectInput {
                name: "comfy-app".into(),
                path: folder.display().to_string(),
            },
        },
    })?
    else {
        return Err("the project was not added".into());
    };
    let CommandResult::SourceRefresh { result, .. } =
        coordinator.execute(LibraryCommand::ObserveSources {
            generation: coordinator.current_generation()?,
            request: engine::library_runtime::SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("the sources were not observed".into());
    };
    let candidates = result
        .candidates
        .into_iter()
        .map(|candidate| candidate.candidate)
        .collect::<Vec<_>>();
    assert!(!candidates.is_empty(), "nothing to adopt");
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: candidates.into_boxed_slice(),
        },
    })?;
    Ok(TrustProjectRef {
        id: project_id,
        name: "comfy-app".into(),
    })
}

/// A Library with a project that needs trust. Its page's review opens the sheet for real once,
/// and the sheet is dismissed.
fn project_that_needs_trust(
    cx: &mut gpui::TestAppContext,
) -> (
    TempLibrary,
    tempfile::TempDir,
    Entity<KitlingDesktop>,
    TrustProjectRef,
    &mut VisualTestContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let project = adopt_project_with_a_script(
        &library,
        &root.path().join("comfy-app"),
        &root.path().join("home"),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    // The Project's page offers the review; its banner opens the sheet.
    view.update_in(cx, |view, window, cx| {
        view.show_project(project.id.clone(), window, cx);
        view.library
            .update(cx, |library, cx| library.review_project_trust(window, cx));
    });
    settle_library(cx);
    assert!(
        matches!(phase(&view, cx), ProjectTrustPhase::Ready { .. }),
        "the review did not read the project: {:?}",
        phase(&view, cx)
    );
    assert!(has_dialog(cx), "the review's sheet did not open");
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.dismiss_project_trust(window, cx));
    });
    assert!(!has_dialog(cx));
    (library, root, view, project, cx)
}

/// A Project's page opens the copy sheet from its banner's review, and Not now closes it with
/// nothing copied.
#[gpui::test]
fn a_projects_page_opens_its_copy_sheet_and_not_now_closes_it(cx: &mut gpui::TestAppContext) {
    let (_library, _root, view, _project, cx) = project_that_needs_trust(cx);
    assert_eq!(phase(&view, cx), ProjectTrustPhase::Closed);
}

/// The twin holds the same Library and project ids, so a grant reaching it would really land.
/// However the dialog is still pressed, nothing is granted.
#[gpui::test]
fn a_sheet_open_at_a_switch_to_a_twin_grants_nothing(cx: &mut gpui::TestAppContext) {
    let (library, _root, view, cx) = ready_trust(cx);
    let project = shown_project(&view, cx);
    let twin = library.twin().unwrap_or_else(|error| panic!("{error}"));
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(twin.path(), window, cx);
    });
    settle_library(cx);
    press_trust(&view, cx);

    assert!(
        !trusted_after_reopening(&view, &project.id, cx),
        "the old Library's sheet granted trust in the twin"
    );
    assert_eq!(phase(&view, cx), ProjectTrustPhase::Closed);
    assert!(!has_dialog(cx), "the old Library's sheet stayed open");
}

/// The new Library has no such project. No sheet stays, and no failure line with its Retry.
#[gpui::test]
fn a_sheet_open_at_a_switch_leaves_no_failure_line(cx: &mut gpui::TestAppContext) {
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _root, view, cx) = ready_trust(cx);
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    press_trust(&view, cx);

    assert_eq!(
        phase(&view, cx),
        ProjectTrustPhase::Closed,
        "the old Library's sheet stayed over the new one"
    );
    assert!(!has_dialog(cx), "the old Library's sheet stayed open");
}

/// The old Library's read answers while the twin's sheet loads the project with the same id:
/// only the twin's own read can fill it.
#[gpui::test]
fn a_read_of_the_old_library_does_not_fill_the_new_librarys_sheet(cx: &mut gpui::TestAppContext) {
    let (library, _root, view, cx) = ready_trust(cx);
    let project = shown_project(&view, cx);
    let twin = library.twin().unwrap_or_else(|error| panic!("{error}"));
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.reload_project_trust(project.clone(), window, cx);
        });
        view.switch_to_library(twin.path(), window, cx);
        view.library
            .read(cx)
            .project_trust
            .clone()
            .update(cx, |sheet, cx| {
                sheet.begin_loading(project.clone(), cx);
            });
    });
    settle_library(cx);

    assert!(
        matches!(phase(&view, cx), ProjectTrustPhase::Loading { .. }),
        "the old Library's read filled the new Library's sheet: {:?}",
        phase(&view, cx)
    );
}

/// A re-open is the same Library: its read still answers.
#[gpui::test]
fn a_read_answered_after_a_reopen_still_fills_the_sheet(cx: &mut gpui::TestAppContext) {
    let (_library, _root, view, cx) = ready_trust(cx);
    let project = shown_project(&view, cx);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.reload_project_trust(project, window, cx);
            library.open_library(window, cx);
        });
    });
    settle_library(cx);

    assert!(
        matches!(phase(&view, cx), ProjectTrustPhase::Ready { .. }),
        "the read did not answer across a re-open: {:?}",
        phase(&view, cx)
    );
}

/// The old Library's grant answers while the new Library's own grant is in flight: only that
/// grant's answer ends its sheet.
#[gpui::test]
fn an_old_grant_does_not_end_the_new_librarys_grant(cx: &mut gpui::TestAppContext) {
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _root, view, cx) = ready_trust(cx);
    let project = shown_project(&view, cx);
    view.update_in(cx, |view, window, cx| {
        grant(view, window, cx);
        view.switch_to_library(other.path(), window, cx);
        view.library.update(cx, |library, cx| {
            library.project_trust.clone().update(cx, |sheet, cx| {
                sheet.begin_loading(project.clone(), cx);
                sheet.receive(
                    &project.id,
                    Ok(engine::project_trust::ProjectTrustSummary {
                        project_id: project.id.clone(),
                        project_name: project.name.clone(),
                        ..Default::default()
                    }),
                    cx,
                );
                assert!(sheet.begin_trust(cx).is_some());
            });
            library.open_project_trust_sheet(&project.name, window, cx);
        });
    });
    settle_library(cx);

    assert!(
        matches!(phase(&view, cx), ProjectTrustPhase::Trusting(_)),
        "the old grant ended the new Library's: {:?}",
        phase(&view, cx)
    );
    assert!(
        has_dialog(cx),
        "the old grant closed the new Library's sheet"
    );
}

/// `close_dialog` pops the top: a sheet opened over something else takes only its own dialog
/// with it, and two sheets open together both go.
#[gpui::test]
fn a_switch_closes_only_the_dialogs_of_the_sheets_it_ends(cx: &mut gpui::TestAppContext) {
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _root, view, cx) = ready_trust(cx);
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.dismiss_project_trust(window, cx));
        // A dialog no sheet owns; the switch has no reason to close it.
        gpui_component::WindowExt::open_dialog(window, cx, |dialog, _, _| dialog.title("Other"));
    });
    settle_library(cx);
    assert!(has_dialog(cx), "the other dialog did not open");
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.review_project_trust(window, cx));
    });
    settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    assert_eq!(phase(&view, cx), ProjectTrustPhase::Closed);
    assert!(
        has_dialog(cx),
        "the switch closed a dialog that is not one of the sheets it ended"
    );
}

/// Two sheets can be open at once, since a quiet check or a fetch opens one unasked.
#[gpui::test]
fn a_switch_closes_every_sheet_it_ends(cx: &mut gpui::TestAppContext) {
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let folder = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _root, view, cx) = ready_trust(cx);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.open_install_sheet(folder.path(), window, cx);
        });
    });
    settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    assert!(!has_dialog(cx), "a sheet of the old Library stayed open");
}

/// Add from Git and Change source folder hold the old Library's data too, and close with it.
#[gpui::test]
fn add_from_git_and_the_source_folder_sheet_close_at_a_switch(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::source_folder::SourceTarget;
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let next = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _root, view, cx) = ready_trust(cx);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.dismiss_project_trust(window, cx);
            library.open_add_from_git(window, cx);
        });
    });
    settle_library(cx);
    assert!(has_dialog(cx), "Add from Git did not open");
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    assert!(
        !view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .add_from_git
            .read(cx)
            .is_shown()),
        "Add from Git stayed"
    );
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .add_from_git_view
            .is_none()),
        "Add from Git kept its fields"
    );
    assert!(!has_dialog(cx), "Add from Git's dialog stayed");

    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.open_change_source_folder(
                SourceTarget {
                    resource_id: desktop_app::test_id("resource"),
                    source_id: desktop_app::test_id("source"),
                    folder: None,
                    name: "notes".into(),
                },
                window,
                cx,
            );
        });
    });
    settle_library(cx);
    assert!(has_dialog(cx), "Change source folder did not open");
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(next.path(), window, cx);
    });
    settle_library(cx);
    assert!(
        !view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .source_folder
            .read(cx)
            .is_shown()),
        "Change source folder stayed"
    );
    assert!(!has_dialog(cx), "Change source folder's dialog stayed");
}

/// Whether `ChooseLibrary` reached the shell, which then shows the folder picker.
fn choose_library_reaches_the_shell(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(crate::actions::ChooseLibrary), cx);
    });
    settle_library(cx);
    cx.did_prompt_for_paths()
}

/// The native menu dispatches `ChooseLibrary` along the focused element's path. The dialog
/// layer is the shell's sibling, so with a sheet open, focused or with nothing focused, the
/// shell's listener is not on it.
#[gpui::test]
fn choose_library_does_not_reach_the_shell_from_an_open_sheet(cx: &mut gpui::TestAppContext) {
    let (_library, _root, view, cx) = ready_trust(cx);
    assert!(has_dialog(cx));
    assert!(
        !choose_library_reaches_the_shell(cx),
        "it fired with the sheet focused"
    );
    cx.update(gpui::Window::blur);
    assert!(
        !choose_library_reaches_the_shell(cx),
        "it fired with nothing focused under the sheet"
    );
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.dismiss_project_trust(window, cx));
        view.focus_handle.focus(window, cx);
    });
    settle_library(cx);
    assert!(
        choose_library_reaches_the_shell(cx),
        "the probe never fires, so it says nothing about the sheet"
    );
    cx.simulate_path_prompt_response(|_| None);
    settle_library(cx);
}

/// The picker is modeless (`NSOpenPanel::beginWithCompletionHandler`), so the window stays
/// live behind it: a sheet opens with the picker up and is open when the picker answers. The
/// answer's switch ends it. The switch is made directly, as answering with a folder would also
/// save it to the real preferences.
#[gpui::test]
fn a_sheet_opened_behind_the_library_picker_closes_at_the_switch(cx: &mut gpui::TestAppContext) {
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _root, view, cx) = ready_trust(cx);
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.dismiss_project_trust(window, cx));
        view.focus_handle.focus(window, cx);
    });
    settle_library(cx);
    assert!(choose_library_reaches_the_shell(cx), "the picker is not up");
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.review_project_trust(window, cx));
    });
    settle_library(cx);
    assert!(
        matches!(phase(&view, cx), ProjectTrustPhase::Ready { .. }),
        "the sheet did not open behind the picker"
    );
    cx.simulate_path_prompt_response(|_| None);
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    assert_eq!(phase(&view, cx), ProjectTrustPhase::Closed);
    assert!(!has_dialog(cx));
}
