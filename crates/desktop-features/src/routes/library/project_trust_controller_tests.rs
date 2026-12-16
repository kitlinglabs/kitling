use super::super::super::project_trust::ProjectTrustPhase;
use super::TrustProjectRef;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{TempLibrary, open_library, settle_library};
use gpui::{AppContext as _, Entity, VisualTestContext};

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
        view.library
            .read(cx)
            .project_trust
            .existing()
            .map_or(ProjectTrustPhase::Closed, |sheet| {
                sheet.read(cx).phase().clone()
            })
    })
}

fn grant(view: &KitlingDesktop, window: &mut gpui::Window, cx: &mut gpui::App) {
    view.library.update(cx, |library, cx| {
        library.trust_project(window, cx);
        assert!(
            matches!(
                library.project_trust.entity(cx).read(cx).phase(),
                ProjectTrustPhase::Trusting(_)
            ),
            "the grant was not submitted"
        );
    });
}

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
    assert_eq!(crate::test_harness::dialog_layers(cx), 0);
}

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
    assert_eq!(crate::test_harness::dialog_layers(cx), 0);
    assert_eq!(
        view.read_with(cx, |view, cx| {
            view.library_route.read(cx).model().projects.len()
        }),
        0,
        "the new Library lists the old Library's project"
    );
}

// A switch and the sheets: nothing of the old Library is asked over the new one.

fn shown_project(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> TrustProjectRef {
    view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .project_trust
            .existing()
            .and_then(|sheet| sheet.read(cx).project())
            .unwrap_or_else(|| panic!("the sheet is about no project"))
    })
}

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
    crate::test_harness::dialog_layers(cx) > 0
}

fn press_trust(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.trust_project(window, cx));
    });
    settle_library(cx);
}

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
    crate::test_harness::install_harness_stub(home, "claude");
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

#[gpui::test]
fn a_projects_page_opens_its_copy_sheet_and_not_now_closes_it(cx: &mut gpui::TestAppContext) {
    let (_library, _root, view, _project, cx) = project_that_needs_trust(cx);
    assert_eq!(phase(&view, cx), ProjectTrustPhase::Closed);
}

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
        view.library.update(cx, |library, cx| {
            library.project_trust.entity(cx).update(cx, |sheet, cx| {
                sheet.begin_loading(project.clone(), cx);
            });
            // The new Library's review shows in its own sheet.
            library
                .open_project_trust_sheet(&project.name, window, cx)
                .unwrap_or_else(|error| panic!("open the trust sheet: {error}"));
        });
    });
    settle_library(cx);

    assert!(
        matches!(phase(&view, cx), ProjectTrustPhase::Loading { .. }),
        "the old Library's read filled the new Library's sheet: {:?}",
        phase(&view, cx)
    );
}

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

#[gpui::test]
fn an_old_grant_does_not_end_the_new_librarys_grant(cx: &mut gpui::TestAppContext) {
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _root, view, cx) = ready_trust(cx);
    let project = shown_project(&view, cx);
    view.update_in(cx, |view, window, cx| {
        grant(view, window, cx);
        view.switch_to_library(other.path(), window, cx);
        view.library.update(cx, |library, cx| {
            library.project_trust.entity(cx).update(cx, |sheet, cx| {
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
            library
                .open_project_trust_sheet(&project.name, window, cx)
                .unwrap_or_else(|error| panic!("open the trust sheet: {error}"));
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

#[gpui::test]
fn a_switch_closes_every_sheet_it_ends(cx: &mut gpui::TestAppContext) {
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let folder = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _root, view, cx) = ready_trust(cx);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.install().clone().update(cx, |flow, cx| {
                flow.open_install_sheet(folder.path(), window, cx);
            });
        });
    });
    settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    assert!(!has_dialog(cx), "a sheet of the old Library stayed open");
}

#[gpui::test]
fn add_from_git_and_the_source_folder_sheet_close_at_a_switch(cx: &mut gpui::TestAppContext) {
    use crate::routes::discover::sources::source_folder::SourceTarget;
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let next = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _root, view, cx) = ready_trust(cx);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.dismiss_project_trust(window, cx);
            library
                .discover()
                .clone()
                .update(cx, |flow, cx| flow.open_add_from_git(window, cx));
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
            .discover()
            .read(cx)
            .add_from_git
            .existing()
            .is_some_and(|sheet| sheet.read(cx).is_shown())),
        "Add from Git stayed"
    );
    assert!(
        view.read_with(cx, |view, cx| view
            .library
            .read(cx)
            .discover()
            .read(cx)
            .add_from_git_view
            .is_none()),
        "Add from Git kept its fields"
    );
    assert!(!has_dialog(cx), "Add from Git's dialog stayed");

    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.discover().clone().update(cx, |flow, cx| {
                flow.open_change_source_folder(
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
            .discover()
            .read(cx)
            .source_folder
            .existing()
            .is_some_and(|sheet| sheet.read(cx).is_shown())),
        "Change source folder stayed"
    );
    assert!(!has_dialog(cx), "Change source folder's dialog stayed");
}

#[gpui::test]
fn adding_a_clean_project_in_the_app_auto_syncs_without_review(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let home = root.path().join("home");
    for dir in [".claude", ".codex", ".cursor"] {
        std::fs::create_dir_all(home.join(dir)).unwrap_or_else(|error| panic!("{error}"));
    }
    for command in ["claude", "codex", "cursor-agent"] {
        crate::test_harness::install_harness_stub(&home, command);
    }
    let project = root.path().join("ember");
    let skill = project.join(".claude/skills/ios-accessibility");
    std::fs::create_dir_all(&skill).unwrap_or_else(|error| panic!("{error}"));
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: ios-accessibility\ndescription: Expert guidance on iOS accessibility\n---\n\n# iOS Accessibility\n",
    )
    .unwrap_or_else(|error| panic!("{error}"));

    let (view, cx) = crate::test_harness::open_library_at_home(
        cx,
        &library,
        &home,
        [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor],
    );
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.add_project_from_path(&project, window, cx);
        });
    });
    settle_library(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    settle_library(cx);

    let summary = view.read_with(cx, |view, cx| {
        view.library_route
            .read(cx)
            .model()
            .library_status_read_model
            .as_ref()
            .and_then(|status| {
                status
                    .projects
                    .iter()
                    .find(|project| project.name == "ember")
            })
            .cloned()
            .unwrap_or_else(|| panic!("ember project summary missing"))
    });
    assert!(summary.trusted, "a clean project should auto-trust on add");
    assert!(
        !summary.needs_trust,
        "a clean project should not show the review banner"
    );
    assert_eq!(
        crate::routes::library::project_page_header::ProjectBanner::of(&summary),
        None
    );
    assert!(
        project
            .join(".agents/skills/ios-accessibility/SKILL.md")
            .is_file(),
        "Codex should receive the clean project skill immediately"
    );
    assert!(
        !project.join(".cursor/skills").exists(),
        "Cursor reads .claude/skills and .agents/skills, so no .cursor/skills folder should be created"
    );
}

#[gpui::test]
fn adding_a_project_with_permissions_stays_untrusted_for_review(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let home = root.path().join("home");
    for dir in [".claude", ".codex", ".cursor"] {
        std::fs::create_dir_all(home.join(dir)).unwrap_or_else(|error| panic!("{error}"));
    }
    for command in ["claude", "codex", "cursor-agent"] {
        crate::test_harness::install_harness_stub(&home, command);
    }
    let project = root.path().join("deploy-app");
    let skill = project.join(".claude/skills/deploy");
    std::fs::create_dir_all(&skill).unwrap_or_else(|error| panic!("{error}"));
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: deploy\ndescription: Deploy the app\nallowed-tools: Bash(git push:*)\n---\n\n# Deploy\n",
    )
    .unwrap_or_else(|error| panic!("{error}"));

    let (view, cx) = crate::test_harness::open_library_at_home(
        cx,
        &library,
        &home,
        [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor],
    );
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.add_project_from_path(&project, window, cx);
        });
    });
    settle_library(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    settle_library(cx);

    let summary = view.read_with(cx, |view, cx| {
        view.library_route
            .read(cx)
            .model()
            .library_status_read_model
            .as_ref()
            .and_then(|status| {
                status
                    .projects
                    .iter()
                    .find(|project| project.name == "deploy-app")
            })
            .cloned()
            .unwrap_or_else(|| panic!("deploy-app project summary missing"))
    });
    assert!(
        !summary.trusted,
        "a project requesting tool permissions must not auto-trust"
    );
    assert!(summary.needs_trust);
    assert_eq!(
        crate::routes::library::project_page_header::ProjectBanner::of(&summary),
        Some(crate::routes::library::project_page_header::ProjectBanner::NotSynced)
    );
    assert!(
        !project.join(".agents/skills").exists(),
        "flagged project skills stay withheld until reviewed"
    );
}

struct Blank;

impl gpui::Render for Blank {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        gpui::Empty
    }
}

/// A sheet that cannot open leaves nothing loading behind it: the next review opens it.
#[gpui::test]
fn a_trust_sheet_that_could_not_open_does_not_hold_the_next(cx: &mut gpui::TestAppContext) {
    let (_library, _root, view, cx) = ready_trust(cx);
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.dismiss_project_trust(window, cx));
    });
    settle_library(cx);
    assert_eq!(phase(&view, cx), ProjectTrustPhase::Closed);

    // A window still being built is not open yet: no sheet can attach to it.
    let library = view.read_with(cx, |view, _| view.library.clone());
    cx.cx.add_window(|window, cx| {
        library.update(cx, |library, cx| library.review_project_trust(window, cx));
        gpui_component::Root::new(cx.new(|_| Blank), window, cx)
    });
    settle_library(cx);
    assert_eq!(phase(&view, cx), ProjectTrustPhase::Closed);

    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.review_project_trust(window, cx));
    });
    settle_library(cx);
    assert!(
        matches!(phase(&view, cx), ProjectTrustPhase::Ready { .. }),
        "the review did not open again: {:?}",
        phase(&view, cx)
    );
    assert!(
        view.read_with(cx, |view, cx| view.library.read(cx).sheet_open(cx)),
        "no sheet shows the review"
    );
}

/// However the sheet closed (here its window went), the review ends with it.
#[gpui::test]
fn a_trust_sheet_closed_by_its_window_ends_the_review(cx: &mut gpui::TestAppContext) {
    let (_library, _root, view, cx) = ready_trust(cx);
    let sheet =
        crate::test_harness::topmost_sheet(cx).unwrap_or_else(|| panic!("the trust sheet is open"));
    cx.cx
        .update_window(sheet, |_, window, _| window.remove_window())
        .unwrap_or_else(|error| panic!("close the sheet's window: {error}"));
    settle_library(cx);
    assert_eq!(phase(&view, cx), ProjectTrustPhase::Closed);
}

fn project_summary(
    view: &Entity<KitlingDesktop>,
    name: &str,
    cx: &VisualTestContext,
) -> engine::read_models::ProjectSummary {
    view.read_with(cx, |view, cx| {
        view.library_route
            .read(cx)
            .model()
            .library_status_read_model
            .as_ref()
            .and_then(|status| status.projects.iter().find(|project| project.name == name))
            .cloned()
            .unwrap_or_else(|| panic!("{name} project summary missing"))
    })
}

/// A settle that arrives while the Project's summary is still being read is not dropped: the
/// read runs again once the first answers, so the Project is judged on what it holds now.
#[gpui::test]
fn a_settle_during_an_auto_trust_read_reads_again(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let home = root.path().join("home");
    for dir in [".claude", ".codex", ".cursor"] {
        std::fs::create_dir_all(home.join(dir)).unwrap_or_else(|error| panic!("{error}"));
    }
    for command in ["claude", "codex", "cursor-agent"] {
        crate::test_harness::install_harness_stub(&home, command);
    }
    // Added with nothing to sync, the Project has nothing to auto-trust and stops waiting.
    let project = root.path().join("deploy-app");
    std::fs::create_dir_all(&project).unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = crate::test_harness::open_library_at_home(
        cx,
        &library,
        &home,
        [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor],
    );
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.add_project_from_path(&project, window, cx);
        });
    });
    settle_library(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    settle_library(cx);
    let project_id = project_summary(&view, "deploy-app", cx).id;
    assert!(
        !view.read_with(cx, |view, cx| view
            .library_route
            .read(cx)
            .is_auto_trusting_project(&project_id)),
        "an empty Project waits for nothing"
    );

    // A clean skill appears later; the next check adopts it and the Project waits for review.
    let skill = project.join(".claude/skills/deploy");
    std::fs::create_dir_all(&skill).unwrap_or_else(|error| panic!("{error}"));
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: deploy\ndescription: Deploy the app\n---\n\n# Deploy\n",
    )
    .unwrap_or_else(|error| panic!("{error}"));
    view.update_in(cx, |view, _, cx| {
        view.library
            .update(cx, crate::routes::library::library_session_controller::LibrarySessionController::queue_refresh);
    });
    settle_library(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    settle_library(cx);
    let waiting = project_summary(&view, "deploy-app", cx);
    assert!(
        waiting.needs_trust && !waiting.trusted,
        "the adopted skill waits for review: {waiting:?}"
    );

    let reads_before = view.read_with(cx, |view, cx| view.library.read(cx).auto_trust_reads.get());
    view.update_in(cx, |view, _, cx| {
        crate::routes::library::library_route::LibraryRoute::mutate(
            &view.library_route,
            cx,
            |route| route.begin_auto_trust_project(project_id.clone()),
        );
        view.library.update(cx, |library, cx| {
            library.settle_pending_auto_trust_projects(cx);
            library.settle_pending_auto_trust_projects(cx);
        });
    });
    settle_library(cx);

    let reads = view.read_with(cx, |view, cx| view.library.read(cx).auto_trust_reads.get());
    assert_eq!(
        reads - reads_before,
        2,
        "the second settle's read was dropped"
    );
    let summary = project_summary(&view, "deploy-app", cx);
    assert!(summary.trusted, "the clean Project did not auto-trust");
    assert_eq!(
        crate::routes::library::project_page_header::ProjectBanner::of(&summary),
        None
    );
    assert!(
        !view.read_with(cx, |view, cx| view
            .library_route
            .read(cx)
            .is_auto_trusting_project(&project_id)),
        "the Project is still waiting to auto-trust"
    );
}
