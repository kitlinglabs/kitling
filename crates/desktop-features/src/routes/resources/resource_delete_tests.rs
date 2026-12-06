use super::*;
use crate::routes::library::library_route::project_library_route_resources;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{TempLibrary, open_another_window, open_library, settle_library};

#[test]
fn deletion_only_clears_the_resource_that_completed() {
    let deleted = desktop_app::test_id::<domain::identifiers::ResourceId>("deleted");
    assert!(deletion_removed_current_selection(Some(&deleted), &deleted));
    assert!(!deletion_removed_current_selection(
        Some(&desktop_app::test_id("new-selection")),
        &deleted
    ));
    assert!(!deletion_removed_current_selection(None, &deleted));
}

/// A Library open on one Skill with its detail loaded.
fn open_with_selected_skill(
    cx: &mut gpui::TestAppContext,
) -> (
    TempLibrary,
    ResourceId,
    gpui::Entity<KitlingDesktop>,
    &mut gpui::VisualTestContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let resource_id = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id.clone()), cx);
            route.request_detail(window, cx);
        });
    });
    settle_library(cx);
    (library, resource_id, view, cx)
}

fn pending(
    view: &gpui::Entity<KitlingDesktop>,
    resource_id: &ResourceId,
    cx: &gpui::VisualTestContext,
) -> bool {
    view.read_with(cx, |view, cx| {
        view.library_route
            .read(cx)
            .resource_mutation_pending(resource_id)
    })
}

/// How many notices the window shows.
fn notice_count(cx: &mut gpui::VisualTestContext) -> usize {
    cx.update(|window, cx| window.notifications(cx).len())
}

fn visible_rows(view: &gpui::Entity<KitlingDesktop>, cx: &gpui::VisualTestContext) -> usize {
    view.read_with(cx, |view, cx| {
        project_library_route_resources(view.library_route.read(cx))
            .page
            .map_or(0, |page| page.entries.len())
    })
}

/// Opens the Delete sheet on the selected Resource and waits for its plan.
fn open_delete_sheet(view: &gpui::Entity<KitlingDesktop>, cx: &mut gpui::VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_resource_deletion(window, cx);
        });
    });
    settle_library(cx);
}

/// Delete in the sheet, with its plan read `aged_ms` ago.
fn press_delete_aged(
    view: &gpui::Entity<KitlingDesktop>,
    aged_ms: i64,
    cx: &mut gpui::VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.delete_sheet.update(cx, |sheet, _| {
                sheet.edit_shown_plans(|plan| plan.created_at_ms -= aged_ms);
            });
            route.confirm_delete_sheet(window, cx);
        });
    });
}

/// Older than the sheet keeps a plan for Delete.
const STALE_MS: i64 = sheet::PLAN_REFRESH_AFTER_MS + 1;

fn sheet_state<R>(
    view: &gpui::Entity<KitlingDesktop>,
    cx: &gpui::VisualTestContext,
    read: impl FnOnce(&sheet::DeleteSheet) -> R,
) -> R {
    view.read_with(cx, |view, cx| {
        read(view.resource_route.read(cx).delete_sheet.read(cx))
    })
}

/// The plan is asked for as the sheet opens, and the sheet shows nothing to delete until it
/// answers: a spinner, and Delete disabled.
#[gpui::test]
fn the_sheet_reads_the_plan_before_it_offers_delete(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::delete_sheet_presenters::{SheetAction, SheetBody};
    let (_library, _resource_id, view, cx) = open_with_selected_skill(cx);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_resource_deletion(window, cx);
        });
    });
    assert!(sheet_state(&view, cx, sheet::DeleteSheet::is_open));
    assert_eq!(
        sheet_state(&view, cx, sheet::DeleteSheet::body),
        SheetBody::Loading
    );
    assert_eq!(
        sheet_state(&view, cx, sheet::DeleteSheet::action),
        SheetAction::Delete {
            label: "Delete skill".to_owned(),
            enabled: false
        }
    );
    settle_library(cx);
    assert!(matches!(
        sheet_state(&view, cx, sheet::DeleteSheet::body),
        SheetBody::Ready { .. }
    ));
    assert_eq!(
        sheet_state(&view, cx, sheet::DeleteSheet::action),
        SheetAction::Delete {
            label: "Delete skill".to_owned(),
            enabled: true
        }
    );
}

/// Delete with a plan older than four minutes reads it again first; nothing is held while it
/// does, and the same plan deletes.
#[gpui::test]
fn a_stale_plan_is_read_again_before_delete(cx: &mut gpui::TestAppContext) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    open_delete_sheet(&view, cx);
    press_delete_aged(&view, STALE_MS, cx);
    assert!(
        sheet_state(&view, cx, sheet::DeleteSheet::busy),
        "the plan was not read again"
    );
    assert!(
        !pending(&view, &resource_id, cx),
        "the Resource was held while its plan was read again"
    );
    settle_library(cx);
    assert!(
        library.head(&resource_id).is_err(),
        "the delete did not run"
    );
    assert!(!sheet_state(&view, cx, sheet::DeleteSheet::is_open));
}

/// Remove › Delete N everywhere on a source with more members than the Library's revision-read
/// queue holds at once: every member is read and offered, not only the first ones admitted.
#[gpui::test]
fn a_large_source_offers_every_member_for_deletion(cx: &mut gpui::TestAppContext) {
    const MEMBERS: usize = 40;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let members = (0..MEMBERS)
        .map(|index| {
            let name = format!("member-{index}");
            let resource_id = library
                .create_skill(&name, "# Member")
                .unwrap_or_else(|error| panic!("{error}"));
            SourceMemberTarget {
                resource_id,
                name,
                kind: ResourceKind::Skill,
            }
        })
        .collect::<Vec<_>>();
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_source_deletion(members, window, cx);
        });
    });
    settle_library(cx);
    assert_eq!(
        notice_count(cx),
        0,
        "a notice said the members couldn't be read"
    );
    assert!(sheet_state(&view, cx, sheet::DeleteSheet::is_open));
    assert_eq!(
        sheet_state(&view, cx, |sheet| sheet.members().len()),
        MEMBERS
    );
}

/// A Delete sheet on many Resources reads every plan in one request, so it is ready in one
/// round trip to the Library however many members it has.
#[gpui::test]
fn a_large_sheet_reads_every_plan_in_one_request(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::delete_sheet_presenters::{MemberReview, SheetAction};
    const MEMBERS: usize = 40;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let members = (0..MEMBERS)
        .map(|index| {
            let name = format!("member-{index}");
            let resource_id = library
                .create_skill(&name, "# Member")
                .unwrap_or_else(|error| panic!("{error}"));
            SourceMemberTarget {
                resource_id,
                name,
                kind: ResourceKind::Skill,
            }
        })
        .collect::<Vec<_>>();
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_source_deletion(members, window, cx);
        });
    });
    settle_library(cx);
    assert_eq!(
        sheet_state(&view, cx, |sheet| sheet
            .members()
            .iter()
            .filter(|member| matches!(member.review, MemberReview::Planned(_)))
            .count()),
        MEMBERS
    );
    assert_eq!(
        sheet_state(&view, cx, sheet::DeleteSheet::action),
        SheetAction::Delete {
            label: format!("Delete {MEMBERS} skills"),
            enabled: true
        }
    );
    let requests = view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .session()
            .subscription()
            .map(desktop_app::supervisor::LibrarySubscription::deletion_plan_requests)
    });
    assert_eq!(requests, Some(1), "the plans were not read in one request");
}

/// Remove › Delete N everywhere reads every member's version in one request before its sheet
/// opens, so the sheet is ready in two round trips to the Library however large the source.
#[gpui::test]
fn a_large_source_reads_its_members_versions_in_one_request(cx: &mut gpui::TestAppContext) {
    const MEMBERS: usize = 40;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let members = (0..MEMBERS)
        .map(|index| {
            let name = format!("member-{index}");
            let resource_id = library
                .create_skill(&name, "# Member")
                .unwrap_or_else(|error| panic!("{error}"));
            SourceMemberTarget {
                resource_id,
                name,
                kind: ResourceKind::Skill,
            }
        })
        .collect::<Vec<_>>();
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_source_deletion(members, window, cx);
        });
    });
    settle_library(cx);
    assert_eq!(
        sheet_state(&view, cx, |sheet| sheet.members().len()),
        MEMBERS
    );
    let requests = view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .session()
            .subscription()
            .map(desktop_app::supervisor::LibrarySubscription::head_requests)
    });
    assert_eq!(
        requests,
        Some(1),
        "the versions were not read in one request"
    );
}

/// Skills `member-0` … created in `library` as one source's `count` members.
fn source_members(library: &TempLibrary, count: usize) -> Vec<SourceMemberTarget> {
    (0..count)
        .map(|index| {
            let name = format!("member-{index}");
            let resource_id = library
                .create_skill(&name, "# Member")
                .unwrap_or_else(|error| panic!("{error}"));
            SourceMemberTarget {
                resource_id,
                name,
                kind: ResourceKind::Skill,
            }
        })
        .collect()
}

/// Remove › Delete N everywhere on `members`, pressed in `view`'s window.
fn remove_source(
    view: &gpui::Entity<KitlingDesktop>,
    members: Vec<SourceMemberTarget>,
    cx: &mut gpui::VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_source_deletion(members, window, cx);
        });
    });
}

/// The Resources the window's open Delete sheet holds a plan for, in member order; `None` when
/// no sheet is open.
fn planned_resources(
    view: &gpui::Entity<KitlingDesktop>,
    cx: &gpui::VisualTestContext,
) -> Option<Vec<ResourceId>> {
    sheet_state(view, cx, |sheet| {
        sheet.is_open().then(|| {
            sheet
                .members()
                .iter()
                .filter_map(|member| match &member.review {
                    MemberReview::Planned(plan) => Some(plan.resource_id.clone()),
                    _ => None,
                })
                .collect()
        })
    })
}

/// Two windows on one Library press Remove › Delete N everywhere at once: each opens its sheet
/// with every member's plan read, and neither says it couldn't read what the source brought.
#[gpui::test]
fn two_windows_removing_a_source_at_once_each_open_a_ready_sheet(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let members = source_members(&library, 3);
    let ids = members
        .iter()
        .map(|member| member.resource_id.clone())
        .collect::<Vec<_>>();
    let (first, cx) = open_library(cx, &library);
    let (second, mut other) = open_another_window(cx, &library);
    remove_source(&first, members.clone(), cx);
    remove_source(&second, members, &mut other);
    settle_library(cx);
    settle_library(&mut other);
    for (window, view, cx) in [("first", &first, &mut *cx), ("second", &second, &mut other)] {
        assert_eq!(notice_count(cx), 0, "the {window} window showed a notice");
        assert_eq!(
            planned_resources(view, cx).as_ref(),
            Some(&ids),
            "the {window} window's sheet"
        );
    }
}

/// Remove › Delete N everywhere pressed twice before the Library answers opens one sheet with
/// every plan read, and no notice: the second press doesn't make the first one fail.
#[gpui::test]
fn pressing_remove_twice_at_once_opens_one_ready_sheet(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let members = source_members(&library, 3);
    let ids = members
        .iter()
        .map(|member| member.resource_id.clone())
        .collect::<Vec<_>>();
    let (view, cx) = open_library(cx, &library);
    remove_source(&view, members.clone(), cx);
    remove_source(&view, members, cx);
    settle_library(cx);
    assert_eq!(
        notice_count(cx),
        0,
        "a notice said the members couldn't be read"
    );
    assert_eq!(planned_resources(&view, cx), Some(ids));
}

/// Two windows each open the Delete sheet at once, on different Skills: each sheet reads its own
/// plan, and neither says it couldn't check.
#[gpui::test]
fn two_windows_deleting_at_once_each_read_their_own_plan(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let review = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let deploy = library
        .create_skill("Deploy", "# Deploy")
        .unwrap_or_else(|error| panic!("{error}"));
    let (first, cx) = open_library(cx, &library);
    let (second, mut other) = open_another_window(cx, &library);
    let windows = [(&first, &review, &mut *cx), (&second, &deploy, &mut other)];
    for (view, resource_id, cx) in windows {
        view.update_in(cx, |view, window, cx| {
            view.resource_route.update(cx, |route, cx| {
                route.select(Some(resource_id.clone()), cx);
                route.request_detail(window, cx);
            });
        });
        settle_library(cx);
    }
    for (view, cx) in [(&first, &mut *cx), (&second, &mut other)] {
        view.update_in(cx, |view, window, cx| {
            view.resource_route.update(cx, |route, cx| {
                route.request_resource_deletion(window, cx);
            });
        });
    }
    settle_library(cx);
    settle_library(&mut other);
    assert_eq!(planned_resources(&first, cx), Some(vec![review]));
    assert_eq!(planned_resources(&second, &other), Some(vec![deploy]));
}

/// A Delete sheet closed and opened again before its first plan answers shows the second read's
/// plan: the first read's answer, whatever it is, belongs to a sheet that is gone.
#[gpui::test]
fn a_sheet_opened_again_before_its_plan_answers_shows_the_new_plan(cx: &mut gpui::TestAppContext) {
    let (_library, resource_id, view, cx) = open_with_selected_skill(cx);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_resource_deletion(window, cx);
            route.close_delete_sheet(window, cx);
            route.request_resource_deletion(window, cx);
        });
    });
    settle_library(cx);
    assert_eq!(notice_count(cx), 0);
    assert_eq!(planned_resources(&view, cx), Some(vec![resource_id]));
}

/// A bulk Delete whose member changed after the sheet read its plan deletes the others and
/// leaves that one as it is, with one notice for the whole run.
#[gpui::test]
fn a_bulk_delete_skips_a_member_that_changed_and_deletes_the_rest(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let members = (0..3)
        .map(|index| {
            let name = format!("member-{index}");
            let resource_id = library
                .create_skill(&name, "# Member")
                .unwrap_or_else(|error| panic!("{error}"));
            SourceMemberTarget {
                resource_id,
                name,
                kind: ResourceKind::Skill,
            }
        })
        .collect::<Vec<_>>();
    let ids = members
        .iter()
        .map(|member| member.resource_id.clone())
        .collect::<Vec<_>>();
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_source_deletion(members, window, cx);
        });
    });
    settle_library(cx);
    let head = library
        .head(&ids[1])
        .unwrap_or_else(|error| panic!("{error}"));
    library
        .update_skill(&ids[1], "member-1", "# Theirs", &head)
        .unwrap_or_else(|error| panic!("{error}"));

    press_delete_aged(&view, 0, cx);
    settle_library(cx);

    assert!(library.head(&ids[0]).is_err() && library.head(&ids[2]).is_err());
    assert!(
        library.head(&ids[1]).is_ok(),
        "the changed member was deleted"
    );
    assert!(
        !pending(&view, &ids[1], cx),
        "the changed member stayed hidden"
    );
    assert_eq!(notice_count(cx), 1);
}

/// A plan that differs when read again is shown with "This changed since you opened it.", and
/// nothing goes until Delete is pressed again.
#[gpui::test]
fn a_plan_that_changed_waits_for_a_second_delete(cx: &mut gpui::TestAppContext) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    open_delete_sheet(&view, cx);
    // The Resource is installed nowhere, so pretend the sheet showed a link it no longer has.
    view.update_in(cx, |view, _, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.delete_sheet.update(cx, |sheet, _| {
                sheet.edit_shown_plans(|plan| {
                    plan.linked_aliases
                        .push(engine::insights::deletion::DeletionArtifactPlan {
                            artifact_id: "gone".into(),
                            display_path: "/gone".into(),
                            harnesses: Vec::new(),
                            scopes: Vec::new(),
                            installation_ids: vec!["gone".into()],
                            source_ids: Vec::new(),
                            source_paths: Vec::new(),
                            source_aliases: Vec::new(),
                            project_ids: Vec::new(),
                            state: engine::insights::deletion::DeletionArtifactState::Clean,
                            reason: None,
                            expected_fingerprint: Some("gone".into()),
                        });
                });
            });
        });
    });
    press_delete_aged(&view, STALE_MS, cx);
    settle_library(cx);
    assert!(sheet_state(&view, cx, sheet::DeleteSheet::changed));
    assert!(sheet_state(&view, cx, sheet::DeleteSheet::is_open));
    assert!(
        library.head(&resource_id).is_ok(),
        "it went without a second press"
    );

    press_delete_aged(&view, 0, cx);
    settle_library(cx);
    assert!(
        library.head(&resource_id).is_err(),
        "the second press did not delete"
    );
}

/// A Usage row read before its Resource changed asks with a stale version: the sheet reads the
/// current version, shows its plan with "This changed since you opened it.", and deletes only
/// on a second press.
#[gpui::test]
fn a_usage_row_that_changed_shows_the_current_plan(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::delete_sheet_presenters::{SheetAction, SheetBody};
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    let target = view.read_with(cx, |view, cx| {
        let route = view.resource_route.read(cx);
        DeletionTarget::from_detail(
            route
                .selected_detail()
                .unwrap_or_else(|| panic!("no detail")),
        )
    });
    let head = library
        .head(&resource_id)
        .unwrap_or_else(|error| panic!("{error}"));
    library
        .update_skill(&resource_id, "Review", "# Review, changed", &head)
        .unwrap_or_else(|error| panic!("{error}"));
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_targets_deletion(vec![target], &[], window, cx);
        });
    });
    settle_library(cx);
    assert!(sheet_state(&view, cx, sheet::DeleteSheet::is_open));
    assert!(sheet_state(&view, cx, sheet::DeleteSheet::changed));
    assert!(matches!(
        sheet_state(&view, cx, sheet::DeleteSheet::body),
        SheetBody::Ready { .. }
    ));
    assert_eq!(
        sheet_state(&view, cx, sheet::DeleteSheet::action),
        SheetAction::Delete {
            label: "Delete skill".to_owned(),
            enabled: true
        }
    );
    assert_eq!(notice_count(cx), 0);
    assert!(
        library.head(&resource_id).is_ok(),
        "it went without a second press"
    );

    press_delete_aged(&view, 0, cx);
    settle_library(cx);
    assert!(
        library.head(&resource_id).is_err(),
        "the second press did not delete"
    );
}

/// The plan is read again after a re-open, so nothing was deleted: the sheet closes, the
/// person hears so, and the row stays.
#[gpui::test]
fn a_reopen_while_a_deletion_is_planned_ends_it(cx: &mut gpui::TestAppContext) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    open_delete_sheet(&view, cx);
    press_delete_aged(&view, STALE_MS, cx);
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    settle_library(cx);

    assert!(!pending(&view, &resource_id, cx));
    assert!(!sheet_state(&view, cx, sheet::DeleteSheet::is_open));
    assert_eq!(visible_rows(&view, cx), 1, "the row stayed hidden");
    assert_eq!(
        library
            .revision_count(&resource_id)
            .unwrap_or_else(|error| panic!("{error}")),
        1
    );
    assert_eq!(notice_count(cx), 1, "the Delete was dropped without a word");
}

/// A re-open at each step of a Delete pressed on a stale plan, from its second read on: whichever step it lands on,
/// the Delete either happens or the person hears it did not, and nothing stays held. Split into
/// [`STEP_SHARDS`](crate::test_harness::STEP_SHARDS) tests by step.
mod a_reopen_at_any_step_of_a_delete_deletes_or_says_so {
    #[gpui::test]
    fn steps_0_mod_4(cx: &mut gpui::TestAppContext) {
        super::reopen_at_each_step_of_a_delete(0, cx);
    }

    #[gpui::test]
    fn steps_1_mod_4(cx: &mut gpui::TestAppContext) {
        super::reopen_at_each_step_of_a_delete(1, cx);
    }

    #[gpui::test]
    fn steps_2_mod_4(cx: &mut gpui::TestAppContext) {
        super::reopen_at_each_step_of_a_delete(2, cx);
    }

    #[gpui::test]
    fn steps_3_mod_4(cx: &mut gpui::TestAppContext) {
        super::reopen_at_each_step_of_a_delete(3, cx);
    }
}

/// One shard of [`a_reopen_at_any_step_of_a_delete_deletes_or_says_so`]: re-opens after each
/// step [`crate::test_harness::shard_steps`] gives shard `first`.
fn reopen_at_each_step_of_a_delete(first: usize, cx: &mut gpui::TestAppContext) {
    for steps in crate::test_harness::shard_steps(first, 2_000) {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx);
        open_delete_sheet(&view, cx);
        press_delete_aged(&view, STALE_MS, cx);
        for _ in 0..steps {
            cx.executor().tick();
        }
        if !pending(&view, &resource_id, cx) && !sheet_state(&view, cx, sheet::DeleteSheet::busy) {
            assert!(steps > 0, "the delete was not in flight");
            return;
        }
        view.update_in(cx, |view, window, cx| {
            view.library
                .update(cx, |library, cx| library.open_library(window, cx));
        });
        settle_library(cx);
        assert_eq!(
            notice_count(cx),
            1,
            "a confirmed Delete ended silently, re-opening after {steps} steps"
        );
        assert!(
            !pending(&view, &resource_id, cx),
            "the Resource stayed held, re-opening after {steps} steps"
        );
        assert_eq!(
            visible_rows(&view, cx),
            usize::from(library.head(&resource_id).is_ok()),
            "the list disagrees with the Library, re-opening after {steps} steps"
        );
    }
    panic!("the delete never answered");
}

/// The row of a delete in flight does not come back across a re-open, and nothing can start
/// on it again, until the delete answers.
#[gpui::test]
fn a_delete_in_flight_keeps_its_row_hidden_across_a_reopen(cx: &mut gpui::TestAppContext) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    let (plan, context) = planned_deletion(&view, cx);
    let listed = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = std::rc::Rc::clone(&listed);
    let observed = resource_id.clone();
    let _subscription = cx.update(|_, cx| {
        let route = view.read(cx).library_route.clone();
        cx.observe(&route, move |route, cx| {
            let page = project_library_route_resources(route.read(cx)).page;
            if page.is_some_and(|page| page.entries.iter().any(|entry| entry.id == observed)) {
                seen.set(true);
            }
        })
    });
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.confirm_resource_deletion(plan, "Review".into(), &context, window, cx);
        });
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
        assert!(
            view.library_route
                .read(cx)
                .resource_mutation_pending(&resource_id),
            "the re-open freed a Resource whose delete is in flight"
        );
    });
    settle_library(cx);

    assert!(!listed.get(), "the row came back while its delete ran");
    assert!(library.head(&resource_id).is_err());
    assert!(!pending(&view, &resource_id, cx));
    assert_eq!(visible_rows(&view, cx), 0);
}

/// The delete answers while the window is detached, so no page can settle it then. The first
/// page of the re-open does, and refreshes stop waiting for it.
#[gpui::test]
fn a_delete_answered_while_detached_settles_on_the_next_page(cx: &mut gpui::TestAppContext) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    let (plan, context) = planned_deletion(&view, cx);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.confirm_resource_deletion(plan, "Review".into(), &context, window, cx);
        });
        view.library
            .update(cx, |library, _| library.session_mut().detach_window());
    });
    settle_library(cx);
    assert!(library.head(&resource_id).is_err());
    assert!(
        pending(&view, &resource_id, cx),
        "a committed delete ended before a page showed the row gone"
    );

    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    settle_library(cx);
    assert!(
        !view.read_with(cx, |view, cx| view
            .library_route
            .read(cx)
            .resource_changes_writing()),
        "refreshes wait for a delete that already ended"
    );
    assert_eq!(visible_rows(&view, cx), 0);
}

/// The delete itself answers after the re-open: it is pending no longer, and its row is gone
/// because the Resource is.
#[gpui::test]
fn a_delete_answered_after_a_reopen_ends(cx: &mut gpui::TestAppContext) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    view.update_in(cx, |view, window, cx| {
        let context = view
            .resource_route
            .read(cx)
            .deletion_context(cx)
            .unwrap_or_else(|error| panic!("{error}"));
        view.resource_route.update(cx, |route, cx| {
            let plan_context = context.clone();
            route
                .request_deletion_plan(
                    &plan_context,
                    window,
                    cx,
                    move |route, reply, window, cx| {
                        let Some(Ok(plan)) = reply else {
                            panic!("the plan did not answer");
                        };
                        route.confirm_resource_deletion(
                            plan,
                            "Review".into(),
                            &context,
                            window,
                            cx,
                        );
                        assert!(
                            route
                                .library_route
                                .read(cx)
                                .resource_mutation_pending(&context.resource_id),
                            "the delete was not submitted"
                        );
                        route
                            .library
                            .update(cx, |library, cx| library.open_library(window, cx));
                    },
                )
                .unwrap_or_else(|error| panic!("{error}"));
        });
    });
    settle_library(cx);

    assert!(
        !pending(&view, &resource_id, cx),
        "the Resource stayed pending after its delete answered"
    );
    assert_eq!(visible_rows(&view, cx), 0, "the deleted Resource is listed");
    assert!(
        library.head(&resource_id).is_err(),
        "the delete did not commit"
    );
    assert_eq!(notice_count(cx), 1, "the delete's notice was dropped");
    assert!(
        view.read_with(cx, |view, cx| view
            .resource_route
            .read(cx)
            .selected_id(cx)
            .is_none()),
        "the deleted Resource stayed selected"
    );
}

/// The selected Resource's deletion, planned and ready to submit.
fn planned_deletion(
    view: &gpui::Entity<KitlingDesktop>,
    cx: &mut gpui::VisualTestContext,
) -> (ResourceDeletionPlan, ResourceDeletionContext) {
    let planned = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot = std::rc::Rc::clone(&planned);
    let context = view.update_in(cx, |view, window, cx| {
        let context = view
            .resource_route
            .read(cx)
            .deletion_context(cx)
            .unwrap_or_else(|error| panic!("{error}"));
        view.resource_route.update(cx, |route, cx| {
            route
                .request_deletion_plan(&context, window, cx, move |_, reply, _, _| {
                    *slot.borrow_mut() = reply;
                })
                .unwrap_or_else(|error| panic!("{error}"));
        });
        context
    });
    settle_library(cx);
    let Some(Ok(plan)) = planned.borrow_mut().take() else {
        panic!("the plan did not answer");
    };
    (plan, context)
}

/// The delete failed after the re-open: the person hears so, and the row is still there.
#[gpui::test]
fn a_delete_refused_after_a_reopen_says_so(cx: &mut gpui::TestAppContext) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    let (plan, context) = planned_deletion(&view, cx);
    // The plan read the old head, so the delete is refused.
    let head = library
        .head(&resource_id)
        .unwrap_or_else(|error| panic!("{error}"));
    library
        .update_skill(&resource_id, "Review", "# Theirs", &head)
        .unwrap_or_else(|error| panic!("{error}"));

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.confirm_resource_deletion(plan, "Review".into(), &context, window, cx);
        });
        assert!(
            view.library_route
                .read(cx)
                .resource_mutation_pending(&resource_id),
            "the delete was not submitted"
        );
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    settle_library(cx);

    assert!(!pending(&view, &resource_id, cx));
    assert_eq!(visible_rows(&view, cx), 1, "the row stayed hidden");
    assert_eq!(notice_count(cx), 1, "the refused delete said nothing");
}

/// Whether the Library list draws the "Review" Skill's row now.
fn review_row_drawn(cx: &mut gpui::VisualTestContext) -> bool {
    crate::test_harness::drawn_option_labels(cx)
        .iter()
        .any(|label| label.starts_with("Review, Skill"))
}

/// The frame after the click no longer draws the row, before the write has run; once the
/// Resource is gone the row stays gone, never coming back for a frame.
#[gpui::test]
fn the_list_hides_a_deleted_row_before_the_write_commits(cx: &mut gpui::TestAppContext) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    let (plan, context) = planned_deletion(&view, cx);
    assert!(review_row_drawn(cx));

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.confirm_resource_deletion(plan, "Review".into(), &context, window, cx);
        });
    });
    assert!(!review_row_drawn(cx), "the row shows after the click");
    assert!(
        library.head(&resource_id).is_ok(),
        "the write ran before the frame"
    );

    let shown = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = std::rc::Rc::clone(&shown);
    let observed = resource_id.clone();
    let _subscription = cx.update(|_, cx| {
        let route = view.read(cx).library_route.clone();
        cx.observe(&route, move |route, cx| {
            let page = project_library_route_resources(route.read(cx)).page;
            if page.is_some_and(|page| page.entries.iter().any(|entry| entry.id == observed)) {
                seen.set(true);
            }
        })
    });
    settle_library(cx);
    assert!(library.head(&resource_id).is_err(), "the delete committed");
    assert!(
        !shown.get(),
        "the row came back between the commit and the re-read"
    );
    assert!(!review_row_drawn(cx));
    assert!(!pending(&view, &resource_id, cx), "the delete settled");
}

/// A delete the Library refuses brings its row back, with one notice saying so.
#[gpui::test]
fn a_refused_delete_restores_its_row_with_one_notice(cx: &mut gpui::TestAppContext) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    let (plan, context) = planned_deletion(&view, cx);
    // The plan read the old head, so the delete is refused.
    let head = library
        .head(&resource_id)
        .unwrap_or_else(|error| panic!("{error}"));
    library
        .update_skill(&resource_id, "Review", "# Theirs", &head)
        .unwrap_or_else(|error| panic!("{error}"));
    let before = notice_count(cx);

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.confirm_resource_deletion(plan, "Review".into(), &context, window, cx);
        });
    });
    assert!(!review_row_drawn(cx), "the row shows after the click");
    settle_library(cx);

    assert!(library.head(&resource_id).is_ok(), "the delete was refused");
    assert!(
        review_row_drawn(cx),
        "the refused delete left its row hidden"
    );
    assert_eq!(notice_count(cx), before + 1, "one notice for the refusal");
    assert!(!pending(&view, &resource_id, cx));
}

/// A delete of the old Library answers after a switch: nothing of it shows in the new one.
#[gpui::test]
fn a_delete_answered_after_a_switch_does_not_reach_the_new_library(cx: &mut gpui::TestAppContext) {
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, _resource_id, view, cx) = open_with_selected_skill(cx);
    let (plan, context) = planned_deletion(&view, cx);

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.confirm_resource_deletion(plan, "Review".into(), &context, window, cx);
        });
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);

    assert_eq!(visible_rows(&view, cx), 0);
    assert_eq!(notice_count(cx), 0, "the new Library shows the old notice");
}

/// A Remove copy the Library will refuse, submitted for the selected Resource: its plan names
/// no artifact on disk.
fn submit_refused_copy_removal(
    route: &mut ResourceRoute,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<ResourceRoute>,
) -> PluginCopyRemoval {
    let context = route
        .deletion_context(cx)
        .unwrap_or_else(|error| panic!("{error}"));
    let removal = PluginCopyRemoval {
        resource_id: context.resource_id.clone(),
        target_id: "target-cc".into(),
        phase: PluginCopyPhase::Removing,
    };
    route.start_plugin_copy_removal(removal.clone(), cx);
    let availability = engine::insights::deletion::AvailabilityRemovalPlan {
        resource_id: context.resource_id.clone(),
        precondition: context.precondition.clone(),
        artifact: engine::insights::deletion::DeletionArtifactPlan {
            artifact_id: "missing".into(),
            display_path: "missing".into(),
            harnesses: Vec::new(),
            scopes: Vec::new(),
            installation_ids: Vec::new(),
            source_ids: Vec::new(),
            source_paths: Vec::new(),
            source_aliases: Vec::new(),
            project_ids: Vec::new(),
            state: engine::insights::deletion::DeletionArtifactState::Clean,
            reason: None,
            expected_fingerprint: None,
        },
        created_at_ms: 0,
    };
    route.submit_plugin_copy_removal(availability, removal.clone(), &context, window, cx);
    removal
}

/// A Remove copy's line shows how it ended, however often the Library re-opened meanwhile.
#[gpui::test]
fn a_copy_removal_answered_after_a_reopen_shows_how_it_ended(cx: &mut gpui::TestAppContext) {
    let (_library, resource_id, view, cx) = open_with_selected_skill(cx);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            submit_refused_copy_removal(route, window, cx);
        });
        assert!(
            view.library_route
                .read(cx)
                .resource_mutation_pending(&resource_id),
            "the removal was not submitted"
        );
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    settle_library(cx);

    assert!(
        !pending(&view, &resource_id, cx),
        "Delete stayed held after the removal answered"
    );
    assert_eq!(
        view.read_with(cx, |view, cx| {
            view.resource_route
                .read(cx)
                .plugin_copy_removal()
                .map(|removal| removal.phase)
        }),
        Some(PluginCopyPhase::Failed(COPY_NOT_REMOVED)),
        "the line lost how its removal ended"
    );
}

/// The phase on the Remove copy line.
fn removal_phase(
    view: &gpui::Entity<KitlingDesktop>,
    cx: &gpui::VisualTestContext,
) -> Option<PluginCopyPhase> {
    view.read_with(cx, |view, cx| {
        view.resource_route
            .read(cx)
            .plugin_copy_removal()
            .map(|removal| removal.phase)
    })
}

/// The same Resource and Target running a Remove copy of the new Library, as a Library holding
/// the same Resource would: the old answer must not end it.
fn start_same_removal_in_the_new_library(
    resource_id: &ResourceId,
    route: &mut ResourceRoute,
    cx: &mut gpui::Context<ResourceRoute>,
) {
    route.select(Some(resource_id.clone()), cx);
    route.start_plugin_copy_removal(
        PluginCopyRemoval {
            resource_id: resource_id.clone(),
            target_id: "target-cc".into(),
            phase: PluginCopyPhase::Removing,
        },
        cx,
    );
}

fn assert_new_removal_still_runs(
    resource_id: &ResourceId,
    view: &gpui::Entity<KitlingDesktop>,
    cx: &gpui::VisualTestContext,
) {
    assert_eq!(
        removal_phase(view, cx),
        Some(PluginCopyPhase::Removing),
        "the old Library's answer reached the new Library's line"
    );
    assert!(
        !pending(view, resource_id, cx),
        "the old Library's removal holds the Resource in the new one"
    );
}

/// A Remove copy of the old Library answers after a switch, with the new Library running one
/// of the same Resource and Target: only that one's own answer ends it.
#[gpui::test]
fn a_copy_removal_answered_after_a_switch_does_not_reach_the_new_library(
    cx: &mut gpui::TestAppContext,
) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    let other = library.twin().unwrap_or_else(|error| panic!("{error}"));
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            submit_refused_copy_removal(route, window, cx);
        });
        view.switch_to_library(other.path(), window, cx);
        view.resource_route.update(cx, |route, cx| {
            start_same_removal_in_the_new_library(&resource_id, route, cx);
        });
    });
    settle_library(cx);
    assert_new_removal_still_runs(&resource_id, &view, cx);
}

/// The same, with the old removal still waiting for its plan at the switch.
#[gpui::test]
fn a_copy_removal_planned_across_a_switch_does_not_reach_the_new_library(
    cx: &mut gpui::TestAppContext,
) {
    let (library, resource_id, view, cx) = open_with_selected_skill(cx);
    let other = library.twin().unwrap_or_else(|error| panic!("{error}"));
    view.update_in(cx, |view, window, cx| {
        let context = view
            .resource_route
            .read(cx)
            .deletion_context(cx)
            .unwrap_or_else(|error| panic!("{error}"));
        view.resource_route.update(cx, |route, cx| {
            route.remove_plugin_copy(
                PluginCopyRemoval {
                    resource_id: resource_id.clone(),
                    target_id: "target-cc".into(),
                    phase: PluginCopyPhase::Removing,
                },
                &context,
                window,
                cx,
            );
        });
        view.switch_to_library(other.path(), window, cx);
        view.resource_route.update(cx, |route, cx| {
            start_same_removal_in_the_new_library(&resource_id, route, cx);
        });
    });
    settle_library(cx);
    assert_new_removal_still_runs(&resource_id, &view, cx);
}

/// A re-open does not free a running Remove copy: Delete still waits for it, its line stays on
/// Removing, and only its own answer ends them.
#[gpui::test]
fn a_copy_removal_keeps_holding_delete_across_a_reopen(cx: &mut gpui::TestAppContext) {
    let (_library, resource_id, view, cx) = open_with_selected_skill(cx);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            submit_refused_copy_removal(route, window, cx);
        });
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    // Detached has been delivered, and the removal has not answered: nothing has run since.
    assert!(
        pending(&view, &resource_id, cx),
        "the re-open freed Delete beside a running Remove copy"
    );
    assert_eq!(
        removal_phase(&view, cx),
        Some(PluginCopyPhase::Removing),
        "the re-open dropped the running line"
    );
    settle_library(cx);
    assert!(!pending(&view, &resource_id, cx));
    assert_eq!(
        removal_phase(&view, cx),
        Some(PluginCopyPhase::Failed(COPY_NOT_REMOVED))
    );
}

/// A switch still ends everything of the old Library at once.
#[gpui::test]
fn a_switch_ends_a_running_copy_removal_at_once(cx: &mut gpui::TestAppContext) {
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_library, resource_id, view, cx) = open_with_selected_skill(cx);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            submit_refused_copy_removal(route, window, cx);
        });
        view.switch_to_library(other.path(), window, cx);
        assert!(
            !view
                .library_route
                .read(cx)
                .resource_mutation_pending(&resource_id)
        );
        assert_eq!(view.resource_route.read(cx).plugin_copy_removal(), None);
    });
}
