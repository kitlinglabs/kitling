//! The Resource detail pane as drawn: its lines about copies, files and plugins, and what each
//! action on them does.

use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{inspector, mount, redraw, rendered, select_resource, settle};
use desktop_app::navigation::Route;
use gpui::prelude::*;
use gpui::{Context, Entity, Window, div};

/// A detail pane over the shell's Resources route, outside the shell, so its events reach only
/// the test.
struct ResourceDetailHarness {
    desktop: Entity<KitlingDesktop>,
    /// Built over the route's inspector, which exists once a selection has opened it.
    detail:
        Option<Entity<crate::routes::resources::resource_route::detail_view::ResourceDetailView>>,
}

impl ResourceDetailHarness {
    const fn new(desktop: Entity<KitlingDesktop>, _: &mut Context<Self>) -> Self {
        Self {
            desktop,
            detail: None,
        }
    }

    /// The detail pane over the route's inspector; build it after a selection opened the
    /// inspector.
    fn detail(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::routes::resources::resource_route::detail_view::ResourceDetailView> {
        if let Some(detail) = &self.detail {
            return detail.clone();
        }
        let inspector = inspector(self.desktop.read(cx), cx);
        let (route, library_route) = {
            let desktop = self.desktop.read(cx);
            (
                desktop.resource_route.clone(),
                desktop.library_route.clone(),
            )
        };
        let selection = route.read(cx).selection().clone();
        let version_history = route.read(cx).version_history().clone();
        let library = self.desktop.read(cx).library.clone();
        let detail = cx.new(|cx| {
            crate::routes::resources::resource_route::detail_view::ResourceDetailView::new(
                inspector,
                &route,
                &selection,
                &library_route,
                version_history,
                &library,
                cx,
            )
        });
        self.detail = Some(detail.clone());
        cx.notify();
        detail
    }
}

impl gpui::Render for ResourceDetailHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().children(self.detail.clone())
    }
}

fn detail_with_sources(
    statuses: &[domain::resource::SourceStatus],
) -> engine::read_models::ResourceDetail {
    let mut detail = desktop_app::resource_test_support::test_resource_detail(
        "resource-1",
        "revision",
        "Read me",
    );
    let mut fields = (*detail.resource).clone();
    fields.sources = statuses
        .iter()
        .enumerate()
        .map(|(index, status)| domain::resource::NativeSourceRef {
            id: format!("source-{index}"),
            harness: domain::harness::HarnessId::ClaudeCode,
            scope: domain::resource::Scope::User,
            project_id: None,
            logical_path: format!("/native/{index}/SKILL.md"),
            real_path: format!("/native/{index}/SKILL.md"),
            format: domain::resource::RepresentationFormat::AgentSkill,
            adopted_digest: "bundle".into(),
            delivered_bundle_digest: None,
            status: *status,
            ownership: domain::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        })
        .collect();
    detail.resource = domain::resource::Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));
    detail
}

fn show_detail_pane(
    detail: engine::read_models::ResourceDetail,
    cx: &mut gpui::TestAppContext,
) -> (Entity<KitlingDesktop>, &mut gpui::VisualTestContext) {
    let (view, harness, cx) = mount(cx, Route::Skills, 0, ResourceDetailHarness::new);
    view.update_in(cx, |view, window, cx| {
        select_resource(view, "resource-1", Some(true), cx);
        view.resource_route
            .update(cx, |route, cx| route.replace_detail(detail, window, cx));
    });
    harness.update_in(cx, ResourceDetailHarness::detail);
    settle(cx);
    (view, cx)
}

/// As a mixed list (a Project's All tab) shows it, where Type shows.
fn show_mixed_detail_pane(
    detail: engine::read_models::ResourceDetail,
    cx: &mut gpui::TestAppContext,
) -> (Entity<KitlingDesktop>, &mut gpui::VisualTestContext) {
    let (view, cx) = show_detail_pane(detail, cx);
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            route.set_kind_filter(crate::routes::library::library_projection::KindFilter::All);
            cx.notify();
        });
    });
    settle(cx);
    (view, cx)
}

fn has(window: &Window, id: &'static str) -> bool {
    gpui_base::test_support::find(window, &[], &id.into()).is_some()
}

/// A detail whose Claude Code user Target the plugin acme-tools provides, every adopted copy
/// gone, with Kitling's copy there in `copy` (none when `None`), removable on its own when
/// `removable`.
fn provided_detail(
    copy: Option<domain::installation::InstallationStatus>,
    removable: bool,
) -> engine::read_models::ResourceDetail {
    use desktop_app::resource_test_support::{test_receipt, test_target};
    const ROOT: &str = "/installed/.claude/skills/review";
    let mut detail = detail_with_sources(&[domain::resource::SourceStatus::Missing]);
    detail.targets = vec![test_target(
        "target-cc",
        domain::harness::HarnessId::ClaudeCode,
    )];
    detail.installation_receipts = copy
        .map(|status| domain::installation::InstallationReceipt {
            id: desktop_app::test_id("installation-cc"),
            absolute_path: ROOT.into(),
            ..test_receipt("cc", domain::harness::HarnessId::ClaudeCode, ROOT, status)
        })
        .into_iter()
        .collect();
    crate::routes::resources::resource_presenters::tests::provided_by_acme(
        detail,
        "target-cc",
        removable,
    )
}

/// A detail whose Claude Code user Target's `CLAUDE.md` holds content Kitling did not write
/// for this Instruction, when `taken`.
fn taken_file_detail(taken: bool) -> engine::read_models::ResourceDetail {
    let mut detail = provided_detail(None, false);
    detail.plugin_provided.clear();
    if taken {
        detail.taken_instruction_files = vec![engine::read_models::TakenInstructionFile {
            target_id: "target-cc".into(),
            file_name: "CLAUDE.md".into(),
        }];
    }
    detail
}

fn replace_shown_detail(
    view: &Entity<KitlingDesktop>,
    detail: engine::read_models::ResourceDetail,
    cx: &mut gpui::VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.resource_route
            .update(cx, |route, cx| route.replace_detail(detail, window, cx));
    });
    settle(cx);
}

fn has_line(id: &'static str, cx: &mut gpui::VisualTestContext) -> bool {
    cx.update(|window, _| {
        gpui_base::test_support::find(window, &[], &(id, 0_usize).into()).is_some()
    })
}

/// `detail` with the copy at `provided_detail`'s Target listed as a residual unreadable copy.
fn with_edited_copy(
    mut detail: engine::read_models::ResourceDetail,
) -> engine::read_models::ResourceDetail {
    detail.taken_copies = vec![engine::read_models::TakenCopy {
        target_ids: vec!["target-cc".into()],
        path: "/installed/.claude/skills/review".into(),
        reason: engine::read_models::TakenCopyReason::Unreadable(
            "its frontmatter isn't valid".into(),
        ),
    }];
    detail
}

/// `provided_detail` with a second provided Target, Codex for the user, holding a removable
/// copy of Kitling's too.
fn two_provided_detail() -> engine::read_models::ResourceDetail {
    let mut detail = provided_detail(Some(domain::installation::InstallationStatus::InSync), true);
    let mut codex = detail.targets[0].clone();
    codex.id = desktop_app::test_id("target-codex");
    codex.harness = domain::harness::HarnessId::Codex;
    detail.targets.push(codex);
    let mut receipt = detail.installation_receipts[0].clone();
    receipt.id = desktop_app::test_id("installation-codex");
    receipt.target_id = desktop_app::test_id("target-codex");
    receipt.harness = domain::harness::HarnessId::Codex;
    receipt.absolute_path = "/installed/.agents/skills/review".into();
    receipt.artifact_root = "/installed/.agents/skills/review".into();
    detail.installation_receipts.push(receipt);
    detail
        .plugin_provided
        .push(engine::read_models::PluginProvidedTarget {
            target_id: "target-codex".into(),
            plugin: "acme-tools".into(),
            marketplace_repository: None,
            plugin_id: None,
            switch: None,
            from: None,
        });
    detail.removable_copies.push("target-codex".into());
    detail
}

#[gpui::test]
fn installed_nowhere_detail_offers_delete_from_library(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_route::detail_view::ResourceDetailEvent;
    use domain::resource::SourceStatus;
    use std::{cell::Cell, rc::Rc};
    let (view, harness, cx) = mount(cx, Route::Skills, 0, ResourceDetailHarness::new);
    let show = |statuses: &[SourceStatus], cx: &mut gpui::VisualTestContext| {
        let detail = detail_with_sources(statuses);
        view.update_in(cx, |view, window, cx| {
            select_resource(view, "resource-1", Some(true), cx);
            view.resource_route
                .update(cx, |route, cx| route.replace_detail(detail, window, cx));
        });
        settle(cx);
    };
    let delete_offered = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &"delete-installed-nowhere-resource".into())
                .is_some()
        })
    };

    // The route builds the inspector the harness's pane shows when a selection first opens it.
    show(&[SourceStatus::Missing, SourceStatus::InSync], cx);
    let detail_view = harness.update_in(cx, ResourceDetailHarness::detail);
    let deletes = Rc::new(Cell::new(0_usize));
    cx.update(|_, cx| {
        let deletes = deletes.clone();
        cx.subscribe(&detail_view, move |_, event, _| {
            if *event == ResourceDetailEvent::Delete {
                deletes.set(deletes.get() + 1);
            }
        })
        .detach();
    });
    settle(cx);
    assert!(!delete_offered(cx), "a present copy remains");

    show(&[SourceStatus::Missing, SourceStatus::Missing], cx);
    let center = cx.update(|window, _| {
        let delete = desktop_ui::rendered_node(window, "delete-installed-nowhere-resource");
        assert_eq!(delete.role(), Some(gpui::Role::Button));
        assert_eq!(delete.label(), Some("Delete from Library"));
        delete.bounds().center()
    });
    cx.simulate_click(center, gpui::Modifiers::none());
    assert_eq!(
        deletes.get(),
        1,
        "Delete from Library uses the existing delete flow"
    );
}

#[gpui::test]
fn an_installed_resource_shows_its_harness_stack_and_no_type_on_its_page(
    cx: &mut gpui::TestAppContext,
) {
    let (_, cx) = show_detail_pane(
        detail_with_sources(&[domain::resource::SourceStatus::InSync]),
        cx,
    );
    cx.update(|window, _| {
        assert!(!has(window, "resource-type-fact"), "Skills names the kind");
        let stack = desktop_ui::rendered_node(window, "resource-harnesses-stack");
        assert_eq!(stack.role(), Some(gpui::Role::Group));
        assert_eq!(stack.label(), Some("Claude Code"));
        for id in [
            "resource-availability-claude-code",
            "resource-identity-row",
            "resource-fact-usage",
        ] {
            assert!(
                gpui_base::test_support::find(window, &[], &id.into()).is_none(),
                "{id} is not drawn"
            );
        }
        desktop_ui::rendered_node(window, "resource-description");
    });
}

#[gpui::test]
fn a_taken_instruction_file_shows_one_line_with_replace_and_keep(cx: &mut gpui::TestAppContext) {
    let (view, cx) = show_detail_pane(taken_file_detail(true), cx);
    cx.update(|window, _| {
        let node = |id: (&'static str, usize)| desktop_ui::rendered_node(window, id);
        let line = node(("resource-taken-file", 0));
        assert_eq!(line.role(), Some(gpui::Role::Group));
        assert_eq!(line.label(), Some("Claude Code already has a CLAUDE.md"));
        assert_eq!(
            node(("resource-taken-file-replace", 0)).label(),
            Some("Replace")
        );
        assert_eq!(node(("resource-taken-file-keep", 0)).label(), Some("Keep"));
    });

    replace_shown_detail(&view, taken_file_detail(false), cx);
    assert!(
        !has_line("resource-taken-file", cx),
        "a free instruction file shows no taken line"
    );
}

#[gpui::test]
fn an_instruction_override_shows_one_status_line(cx: &mut gpui::TestAppContext) {
    let mut detail = taken_file_detail(false);
    detail.targets[0].harness = domain::harness::HarnessId::Codex;
    let mut overridden = detail.clone();
    overridden.instruction_overrides = vec![engine::read_models::InstructionOverride {
        target_id: "target-cc".into(),
        file_name: "AGENTS.override.md".into(),
    }];
    let (view, cx) = show_detail_pane(overridden, cx);
    cx.update(|window, _| {
        let line = desktop_ui::rendered_node(window, ("resource-delivery-note", 0_usize));
        assert_eq!(line.role(), Some(gpui::Role::Status));
        assert_eq!(
            line.label(),
            Some("Codex is using AGENTS.override.md instead")
        );
    });

    replace_shown_detail(&view, detail, cx);
    assert!(
        !has_line("resource-delivery-note", cx),
        "no override shows no line"
    );
}

#[gpui::test]
fn replace_and_keep_send_their_own_intent(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_presenters::TakenFileChoice;
    use crate::routes::resources::resource_route::detail_view::ResourceDetailEvent;
    let (view, harness, cx) = mount(cx, Route::Skills, 0, ResourceDetailHarness::new);
    view.update_in(cx, |view, window, cx| {
        select_resource(view, "resource-1", Some(true), cx);
        view.resource_route.update(cx, |route, cx| {
            route.replace_detail(taken_file_detail(true), window, cx);
        });
    });
    let detail_view = harness.update_in(cx, ResourceDetailHarness::detail);
    settle(cx);
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    cx.update({
        let events = events.clone();
        |_, cx| {
            cx.subscribe(&detail_view, move |_, event: &ResourceDetailEvent, _| {
                events.borrow_mut().push(event.clone());
            })
            .detach();
        }
    });
    for id in ["resource-taken-file-replace", "resource-taken-file-keep"] {
        cx.run_until_parked();
        redraw(cx);
        let bounds =
            cx.update(|window, _| desktop_ui::rendered_node(window, (id, 0_usize)).bounds());
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        settle(cx);
    }
    assert_eq!(
        *events.borrow(),
        [
            ResourceDetailEvent::TakenFile(0, TakenFileChoice::Replace),
            ResourceDetailEvent::TakenFile(0, TakenFileChoice::Keep),
        ]
    );
}

#[gpui::test]
fn saved_copies_render_no_inline_note_under_versions(cx: &mut gpui::TestAppContext) {
    let mut detail = provided_detail(None, false);
    detail.recent_saved_copies = vec![engine::read_models::SavedCopyNote {
        harness: domain::harness::HarnessId::Cursor,
        revision_id: desktop_app::test_id::<domain::identifiers::RevisionId>("rev-saved-cursor"),
    }];
    let (_, cx) = show_detail_pane(detail, cx);
    redraw(cx);
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &gpui::ElementId::from(("resource-saved-copy", 0_usize)),
            )
            .is_none(),
            "saved copies must not render an inline note under Versions"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &gpui::ElementId::from(("resource-saved-copy-view", 0_usize)),
            )
            .is_none(),
            "saved copies must not render an inline View button under Versions"
        );
    });
}

#[gpui::test]
fn a_provided_target_reads_as_installed_without_a_line(cx: &mut gpui::TestAppContext) {
    let (_, cx) = show_detail_pane(provided_detail(None, false), cx);
    assert!(
        !cx.update(|window, _| {
            gpui_base::test_support::find(
                window,
                &[],
                &("resource-plugin-provided", 0_usize).into(),
            )
            .is_some()
        }),
        "nothing to say beyond where it is from"
    );
    assert!(
        !rendered("resource-installed-in-none", cx),
        "a plugin provides it, so it is installed somewhere"
    );
    assert!(
        !rendered("resource-installed-nowhere-badge", cx),
        "no Not installed anywhere badge while a plugin provides it"
    );
    assert!(
        !cx.update(|window, _| {
            gpui_base::test_support::find(
                window,
                &[],
                &("resource-plugin-provided-remove", 0_usize).into(),
            )
            .is_some()
        }),
        "no copy of Kitling's, nothing to remove"
    );
}

#[gpui::test]
fn remove_copy_steps_replace_the_action_and_keep_focus(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_presenters::{
        COPY_NOT_REMOVED, PluginCopyPhase, PluginCopyRemoval,
    };
    let (view, cx) = show_detail_pane(
        provided_detail(Some(domain::installation::InstallationStatus::InSync), true),
        cx,
    );
    let node = |id: (&'static str, usize), cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| desktop_ui::rendered_node(window, id))
    };
    assert_eq!(
        node(("resource-plugin-provided-remove", 0_usize), cx).label(),
        Some(crate::routes::resources::resource_presenters::REMOVE_COPY)
    );
    let removal = PluginCopyRemoval {
        resource_id: desktop_app::test_id("resource-1"),
        target_id: "target-cc".into(),
        phase: PluginCopyPhase::Removing,
    };
    view.update(cx, |view, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.set_plugin_copy_removal(Some(removal.clone()), cx);
        });
    });
    settle(cx);
    assert_eq!(
        node(("resource-plugin-provided-remove", 0_usize), cx).label(),
        Some("Removing"),
        "Remove copy has its own busy state"
    );

    let finish = |phase, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.resource_route.update(cx, |route, cx| {
                route.finish_plugin_copy_removal(removal.clone(), phase, window, cx);
            });
        });
        settle(cx);
    };
    finish(PluginCopyPhase::Failed(COPY_NOT_REMOVED), cx);
    let status = node(("resource-plugin-provided-status", 0_usize), cx);
    assert_eq!(status.role(), Some(gpui::Role::Status));
    assert_eq!(
        status.label(),
        Some(crate::routes::resources::resource_presenters::COPY_NOT_REMOVED)
    );
    assert_eq!(
        node(("resource-plugin-provided-remove", 0_usize), cx).label(),
        Some(crate::presenters::TRY_AGAIN),
        "one recovery, on the line"
    );
    assert_eq!(
        node(("resource-plugin-provided-reason", 0_usize), cx).focused(),
        Some(true),
        "focus lands on the line's reason"
    );

    finish(PluginCopyPhase::Removed, cx);
    assert_eq!(
        node(("resource-plugin-provided-status", 0_usize), cx).label(),
        Some(crate::routes::resources::resource_presenters::COPY_REMOVED)
    );
    assert!(!cx.update(|window, _| {
        gpui_base::test_support::find(
            window,
            &[],
            &("resource-plugin-provided-remove", 0_usize).into(),
        )
        .is_some()
    }));
    assert_eq!(
        node(("resource-plugin-provided-reason", 0_usize), cx).focused(),
        Some(true)
    );

    // The refreshed detail has no copy of Kitling's left: still installed, by the plugin.
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.replace_detail(provided_detail(None, false), window, cx);
        });
    });
    settle(cx);
    assert_eq!(
        node(("resource-plugin-provided-status", 0_usize), cx).label(),
        Some(crate::routes::resources::resource_presenters::COPY_REMOVED)
    );
    assert!(!rendered("resource-installed-in-none", cx));
    assert!(!rendered("resource-installed-nowhere-badge", cx));
}

#[gpui::test]
fn remove_copy_without_a_library_says_why_on_its_line(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_route::detail_view::ResourceDetailEvent;
    let (view, cx) = show_detail_pane(
        provided_detail(Some(domain::installation::InstallationStatus::InSync), true),
        cx,
    );
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.handle_detail_event(ResourceDetailEvent::RemovePluginCopy(0), window, cx);
        });
    });
    settle(cx);
    assert!(
        !cx.has_pending_prompt(),
        "with no Library open, it does not ask about a removal it cannot do"
    );
    cx.update(|window, _| {
        let status =
            desktop_ui::rendered_node(window, ("resource-plugin-provided-status", 0_usize));
        assert_eq!(
            status.label(),
            Some(crate::routes::resources::resource_presenters::COPY_NOT_REMOVED)
        );
        assert_eq!(
            desktop_ui::rendered_node(window, ("resource-plugin-provided-remove", 0_usize)).label(),
            Some(crate::presenters::TRY_AGAIN)
        );
    });
}

#[gpui::test]
fn an_edited_copy_does_not_hide_a_missing_copy_elsewhere(cx: &mut gpui::TestAppContext) {
    let mut detail = with_edited_copy(provided_detail(
        Some(domain::installation::InstallationStatus::Modified),
        false,
    ));
    let mut codex = detail.targets[0].clone();
    codex.id = desktop_app::test_id("target-codex");
    codex.harness = domain::harness::HarnessId::Codex;
    detail.targets.push(codex);
    let mut missing = detail.installation_receipts[0].clone();
    missing.id = desktop_app::test_id("installation-codex");
    missing.target_id = desktop_app::test_id("target-codex");
    missing.harness = domain::harness::HarnessId::Codex;
    missing.absolute_path = "/installed/.agents/skills/review".into();
    missing.artifact_root = "/installed/.agents/skills/review".into();
    missing.status = domain::installation::InstallationStatus::Missing;
    detail.installation_receipts.push(missing);
    let (_, cx) = show_detail_pane(detail, cx);
    assert!(
        rendered("resource-attention", cx),
        "the Missing Codex copy still needs attention"
    );
}

#[gpui::test]
fn an_edited_provided_copy_offers_show_in_finder_and_never_review(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_presenters::SHOW_COPY_IN_FINDER;
    let (_, cx) = show_detail_pane(
        with_edited_copy(provided_detail(
            Some(domain::installation::InstallationStatus::Modified),
            false,
        )),
        cx,
    );
    redraw(cx);
    cx.update(|window, _| {
        let node = |id: &'static str| desktop_ui::rendered_node(window, (id, 0_usize));
        let status = node("resource-plugin-provided-status");
        assert_eq!(status.role(), Some(gpui::Role::Status));
        assert_eq!(
            status.label(),
            Some(crate::routes::resources::resource_presenters::COPY_EDITED)
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &("resource-plugin-provided-remove", 0_usize).into()
            )
            .is_none()
        );
        assert_eq!(
            node("resource-taken-copy").label(),
            Some("Not synced: Claude Code's copy can't be read (its frontmatter isn't valid).")
        );
        let show = node("resource-taken-copy-show");
        assert_eq!(show.role(), Some(gpui::Role::Button));
        assert_eq!(show.label(), Some(SHOW_COPY_IN_FINDER));
        assert!(
            gpui_base::test_support::snapshots(window)
                .iter()
                .all(|node| node.label() != Some("Review")),
            "nothing offers Review for a copy"
        );
    });
    assert!(
        !rendered("resource-delivery-exception", cx),
        "said once, on the copy's own lines"
    );
    assert!(
        !rendered("resource-attention", cx),
        "nor given an attention line"
    );
}

#[gpui::test]
fn a_harness_copy_shows_no_exception_line(cx: &mut gpui::TestAppContext) {
    use domain::resource::SourceStatus;
    let (_, cx) = show_detail_pane(detail_with_sources(&[SourceStatus::InSync]), cx);
    assert!(cx.update(|window, _| {
        gpui_base::test_support::find(window, &[], &"resource-delivery-exception".into()).is_none()
    }));
}

#[gpui::test]
fn the_header_edit_button_becomes_cancel_and_save_while_editing(cx: &mut gpui::TestAppContext) {
    let (view, cx) = show_detail_pane(detail_with_sources(&[]), cx);
    let toggle = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| desktop_ui::rendered_node(window, "resource-edit-toggle"))
    };
    let source_mode = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| inspector(view, cx).read(cx).editing())
    };
    let edit = toggle(cx);
    assert_eq!(edit.role(), Some(gpui::Role::Button));
    assert_eq!(edit.label(), Some("Edit"));
    assert!(!source_mode(cx));
    assert!(
        cx.update(|window, _| gpui_base::test_support::find(
            window,
            &[],
            &"resource-content-mode-selector".into()
        )
        .is_none()),
        "no Preview and Edit tabs"
    );

    cx.simulate_click(edit.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    assert!(source_mode(cx));
    let (cancel, save) = cx.update(|window, _| {
        (
            desktop_ui::rendered_node(window, "cancel-resource-edit"),
            desktop_ui::rendered_node(window, "save-resource-edit"),
        )
    });
    assert_eq!(cancel.label(), Some("Cancel"));
    assert_eq!(save.label(), Some("Save"));
    assert_eq!(
        save.disabled(),
        Some(true),
        "nothing changed, nothing to save"
    );
    assert!(
        cx.update(|window, _| gpui_base::test_support::find(
            window,
            &[],
            &"resource-edit-toggle".into()
        )
        .is_none()),
        "no Done"
    );

    // This pane is not the route's own, so Cancel's report is applied here as the route does;
    // the Library tests click it end to end.
    view.update_in(cx, |view, window, cx| {
        view.resource_route
            .update(cx, |route, cx| route.discard_and_finish_editing(window, cx));
    });
    settle(cx);
    assert!(!source_mode(cx));
    assert_eq!(toggle(cx).label(), Some("Edit"));
}

#[gpui::test]
fn a_refused_remove_copy_keeps_the_running_one(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_presenters::{PluginCopyPhase, PluginCopyRemoval};
    let (view, cx) = show_detail_pane(two_provided_detail(), cx);
    let resource_id = desktop_app::test_id::<domain::identifiers::ResourceId>("resource-1");
    let removing = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.resource_route.read(cx).plugin_copy_removal().cloned()
        })
    };
    let first = PluginCopyRemoval {
        resource_id,
        target_id: "target-cc".into(),
        phase: PluginCopyPhase::Removing,
    };
    view.update(cx, |view, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.start_plugin_copy_removal(first.clone(), cx);
        });
    });
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_plugin_copy_removal(1, window, cx);
        });
    });
    settle(cx);
    assert_eq!(
        removing(cx),
        Some(first.clone()),
        "the running one stays Removing"
    );
    assert!(!cx.has_pending_prompt(), "the second removal asked anyway");
    assert_eq!(
        cx.update(|window, _| desktop_ui::rendered_node(
            window,
            ("resource-plugin-provided-remove", 0_usize)
        ))
        .label(),
        Some("Removing")
    );

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.finish_plugin_copy_removal(first.clone(), PluginCopyPhase::Removed, window, cx);
        });
    });
    assert_eq!(
        removing(cx).map(|removal| removal.phase),
        Some(PluginCopyPhase::Removed)
    );
}

#[gpui::test]
fn a_remove_copy_line_ends_with_its_answer_or_a_library_switch(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::library_session_controller::LibrarySessionEvent;
    use crate::routes::resources::resource_presenters::{PluginCopyPhase, PluginCopyRemoval};
    let (view, cx) = show_detail_pane(
        provided_detail(Some(domain::installation::InstallationStatus::InSync), true),
        cx,
    );
    let resource_id = desktop_app::test_id::<domain::identifiers::ResourceId>("resource-1");
    let removing = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.resource_route.read(cx).plugin_copy_removal().cloned()
        })
    };
    let removal = PluginCopyRemoval {
        resource_id,
        target_id: "target-cc".into(),
        phase: PluginCopyPhase::Removing,
    };
    view.update(cx, |view, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.start_plugin_copy_removal(removal.clone(), cx);
        });
    });
    assert_eq!(removing(cx), Some(removal.clone()));

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.finish_plugin_copy_removal(removal.clone(), PluginCopyPhase::Removed, window, cx);
        });
    });
    assert_eq!(
        removing(cx).map(|removal| removal.phase),
        Some(PluginCopyPhase::Removed),
        "the line shows how it ended"
    );

    view.update(cx, |view, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.start_plugin_copy_removal(removal.clone(), cx);
        });
    });
    let library = view.read_with(cx, |view, _| view.library.clone());
    library.update(cx, |_, cx| cx.emit(LibrarySessionEvent::Detached));
    settle(cx);
    assert_eq!(
        removing(cx),
        Some(removal.clone()),
        "a re-open does not end a removal whose answer is still coming"
    );

    view.update(cx, |view, cx| {
        view.resource_route.update(
            cx,
            crate::routes::resources::resource_route::ResourceRoute::reset_for_library_switch,
        );
    });
    assert_eq!(removing(cx), None, "the line does not stay on Removing");
}

#[gpui::test]
fn uninstall_plugin_asks_then_runs_the_harnesss_own_uninstall(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_presenters::{PLUGIN_UNINSTALLED, UNINSTALL_PLUGIN};
    use crate::routes::resources::resource_route::detail_view::ResourceDetailEvent;
    let mut detail = provided_detail(None, false);
    detail.plugin_provided[0].plugin_id = Some("acme-tools@acme".into());
    detail.off = true;
    let (view, cx) = show_detail_pane(detail.clone(), cx);
    let label = |id: &'static str, cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            desktop_ui::rendered_node(window, (id, 0_usize))
                .label()
                .map(str::to_owned)
        })
    };
    assert_eq!(
        label("resource-plugin-provided-uninstall", cx).as_deref(),
        Some(UNINSTALL_PLUGIN),
        "an Off Resource still shows the plugin that loads it"
    );

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.handle_detail_event(ResourceDetailEvent::UninstallPlugin(0), window, cx);
        });
    });
    settle(cx);
    assert!(cx.has_pending_prompt(), "it asks before uninstalling");
    cx.simulate_prompt_answer("Uninstall");
    settle(cx);
    assert_eq!(
        label("resource-plugin-uninstall-status", cx).as_deref(),
        Some(PLUGIN_UNINSTALLED)
    );

    let show = |detail, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.resource_route
                .update(cx, |route, cx| route.replace_detail(detail, window, cx));
        });
        settle(cx);
    };
    let mut gone = detail.clone();
    gone.plugin_provided.clear();
    show(gone, cx);
    show(detail, cx);
    assert_eq!(
        label("resource-plugin-provided-uninstall", cx).as_deref(),
        Some(UNINSTALL_PLUGIN),
        "the plugin was installed again"
    );
}

#[gpui::test]
fn no_uninstall_is_offered_for_a_plugin_id_that_is_not_plain(cx: &mut gpui::TestAppContext) {
    let mut detail = provided_detail(None, false);
    detail.plugin_provided[0].plugin_id = Some("--all@acme".into());
    let (_, cx) = show_detail_pane(detail, cx);
    assert!(!has_line("resource-plugin-provided-uninstall", cx));
}

#[gpui::test]
fn off_resource_details_show_neutral_off_pill_and_keep_off_line_label(
    cx: &mut gpui::TestAppContext,
) {
    let mut detail = desktop_app::resource_test_support::test_resource_detail(
        "resource-1",
        "revision",
        "Read me",
    );
    detail.off = true;
    let (_, cx) = show_detail_pane(detail, cx);
    cx.update(|window, _| {
        let line = desktop_ui::rendered_node(window, "resource-off");
        assert_eq!(line.role(), Some(gpui::Role::Group));
        assert_eq!(line.label(), Some("Off. In your Library only"));
        let badge = desktop_ui::rendered_node(window, "resource-off-badge");
        assert_eq!(badge.role(), Some(gpui::Role::Label));
        assert_eq!(badge.label(), Some("Off"));
        let turn_on = desktop_ui::rendered_node(window, "resource-turn-on");
        assert_eq!(turn_on.role(), Some(gpui::Role::Button));
    });
}

#[gpui::test]
fn instruction_detail_shows_instruction_type_and_omits_run_with(cx: &mut gpui::TestAppContext) {
    let mut detail = detail_with_sources(&[domain::resource::SourceStatus::InSync]);
    let mut fields = (*detail.resource).clone();
    fields.kind = domain::resource::ResourceKind::Instruction;
    detail.resource = domain::resource::Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));
    let (_, cx) = show_mixed_detail_pane(detail, cx);
    cx.update(|window, _| {
        let kind = desktop_ui::rendered_node(window, "resource-type-fact");
        assert_eq!(kind.role(), Some(gpui::Role::Label));
        assert_eq!(kind.label(), Some("Instruction"));
        assert!(
            gpui_base::test_support::find(window, &[], &"resource-run-with-fact-value".into())
                .is_none(),
            "nothing runs an Instruction by name"
        );
        // An Instruction keeps its Harnesses row.
        desktop_ui::rendered_node(window, "resource-harnesses-stack");
    });
}

#[gpui::test]
fn detail_with_multiple_harnesses_shows_sorted_harness_stack(cx: &mut gpui::TestAppContext) {
    use desktop_app::resource_test_support::test_receipt;
    use domain::harness::HarnessId;
    use domain::installation::InstallationStatus;

    let mut detail = detail_with_sources(&[domain::resource::SourceStatus::InSync]);
    detail.installation_receipts = vec![
        test_receipt(
            "cursor",
            HarnessId::Cursor,
            "/installed/.cursor/skills/review",
            InstallationStatus::InSync,
        ),
        test_receipt(
            "codex",
            HarnessId::Codex,
            "/installed/.codex/skills/review",
            InstallationStatus::InSync,
        ),
    ];
    let (_, cx) = show_detail_pane(detail, cx);
    cx.update(|window, _| {
        let stack = desktop_ui::rendered_node(window, "resource-harnesses-stack");
        assert_eq!(stack.role(), Some(gpui::Role::Group));
        assert_eq!(stack.label(), Some("Claude Code, Codex, Cursor"));
    });
}

#[gpui::test]
fn off_resource_shows_type_and_hides_harnesses(cx: &mut gpui::TestAppContext) {
    let mut detail = detail_with_sources(&[domain::resource::SourceStatus::InSync]);
    detail.off = true;
    let (_, cx) = show_mixed_detail_pane(detail, cx);
    cx.update(|window, _| {
        let kind = desktop_ui::rendered_node(window, "resource-type-fact");
        assert_eq!(kind.role(), Some(gpui::Role::Label));
        assert_eq!(kind.label(), Some("Skill"));
        for id in [
            "resource-harnesses-fact-value",
            "resource-harnesses-stack",
            "resource-installed-in-none",
            "resource-harnesses-none",
            "resource-run-with-fact-value",
            "resource-not-delivered",
        ] {
            assert!(
                gpui_base::test_support::find(window, &[], &id.into()).is_none(),
                "{id} is hidden when Resource is Off"
            );
        }
    });
}

#[gpui::test]
fn active_resource_with_no_harnesses_says_not_delivered_with_the_set_up_action(
    cx: &mut gpui::TestAppContext,
) {
    use crate::test_harness::{TempLibrary, open_library_at_home, select, settle_library};

    let library = TempLibrary::new()
        .unwrap_or_else(|error| panic!("temp library should initialize: {error}"));
    let home =
        tempfile::tempdir().unwrap_or_else(|error| panic!("temp home should initialize: {error}"));
    let review = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("skill should be created: {error}"));
    let (view, cx) = open_library_at_home(cx, &library, home.path(), []);
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(1000.)));
    select(&view, &review, cx);
    // In regular width the sidebar's footer already says no harness gets the Library, so Run
    // with says "Not delivered to any harness" with no duplicate Choose harnesses button, in the
    // Harnesses row's place.
    cx.update(|window, _| {
        let none = desktop_ui::rendered_node(window, "resource-not-delivered");
        assert_eq!(none.role(), Some(gpui::Role::Label));
        assert_eq!(
            none.label(),
            Some(crate::routes::resources::run_with::NOT_DELIVERED)
        );
        for id in ["resource-harnesses-none", "resource-installed-in-none"] {
            assert!(
                gpui_base::test_support::find(window, &[], &id.into()).is_none(),
                "{id}: Run with already says it"
            );
        }
        assert!(
            gpui_base::test_support::find(window, &[], &"resource-set-up-harnesses".into())
                .is_none(),
            "no Choose harnesses button while the footer says no harness"
        );
    });

    // In compact width the details pane takes the list's place and shows the recovery button.
    cx.simulate_resize(gpui::size(gpui::px(600.), gpui::px(800.)));
    settle_library(cx);
    cx.update(|window, _| {
        desktop_ui::rendered_node(window, "resource-not-delivered");
        let set_up = desktop_ui::rendered_node(window, "resource-set-up-harnesses");
        assert_eq!(set_up.role(), Some(gpui::Role::Button));
        assert_eq!(
            set_up.label(),
            Some(crate::presenters::FINISH_SETUP),
            "not set up"
        );
    });

    // Once Setup is confirmed with no harness, the way on is choosing one.
    cx.update(|_, cx| {
        drop(desktop_app::preference_writer::change_setup(
            desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
                confirmed: true,
                enabled_mask: 0,
                offered_mask: 0,
            },
            cx,
        ));
    });
    settle_library(cx);
    cx.update(|window, _| {
        let set_up = desktop_ui::rendered_node(window, "resource-set-up-harnesses");
        assert_eq!(
            set_up.label(),
            Some(crate::presenters::CHOOSE_HARNESSES),
            "Library only"
        );
    });
}

#[test]
fn the_installed_nowhere_action_follows_setup() {
    use crate::routes::resources::resource_route::detail_view::{ResourceDetailEvent, facts};
    use desktop_app::setup_stage::SetupStage::{Delivering, LibraryOnly, NotSetUp};
    for (stage, expected) in [
        (
            NotSetUp,
            (
                crate::presenters::FINISH_SETUP,
                ResourceDetailEvent::FinishSetup,
            ),
        ),
        (
            LibraryOnly,
            (
                crate::presenters::CHOOSE_HARNESSES,
                ResourceDetailEvent::SetUpHarnesses,
            ),
        ),
        (
            Delivering,
            (
                crate::presenters::CHOOSE_HARNESSES,
                ResourceDetailEvent::SetUpHarnesses,
            ),
        ),
    ] {
        assert_eq!(facts::set_up_action(stage), expected, "{stage:?}");
    }
}

#[gpui::test]
fn the_summary_is_a_full_bleed_band_above_the_instructions(cx: &mut gpui::TestAppContext) {
    let (_, cx) = show_detail_pane(
        detail_with_sources(&[domain::resource::SourceStatus::InSync]),
        cx,
    );
    let pane = cx
        .debug_bounds("resource-detail-header")
        .unwrap_or_else(|| panic!("the details draw their header"));
    let facts = cx
        .debug_bounds("resource-facts")
        .unwrap_or_else(|| panic!("the details draw their facts"));
    cx.update(|window, _| {
        let band = desktop_ui::rendered_node(window, "resource-detail-summary").bounds();
        assert_eq!(
            band.left(),
            pane.left(),
            "the band starts at the pane's edge"
        );
        assert_eq!(
            band.right(),
            pane.right(),
            "the band ends at the pane's edge"
        );
        assert!(
            band.top() >= pane.bottom(),
            "the band sits under the header"
        );
        let description = desktop_ui::rendered_node(window, "resource-description").bounds();
        for (name, part) in [("facts", facts), ("description", description)] {
            assert!(
                part.top() >= band.top() && part.bottom() <= band.bottom(),
                "the {name} sit inside the band"
            );
        }
    });
}

#[gpui::test]
fn a_long_description_is_clamped_behind_show_more(cx: &mut gpui::TestAppContext) {
    let (view, cx) = show_detail_pane(
        detail_with_sources(&[domain::resource::SourceStatus::InSync]),
        cx,
    );
    cx.update(|window, _| {
        assert!(
            !has(window, "resource-description-disclosure"),
            "a short description shows whole"
        );
    });
    let long = "Use when reviewing a change: check correctness, clarity, naming, error \
                handling, tests that are missing, and anything that would surprise the next \
                reader of the code, then summarize what to fix first.";
    view.update_in(cx, |view, window, cx| {
        let inspector = inspector(view, cx);
        inspector.update(cx, |inspector, cx| {
            inspector.description().update(cx, |input, cx| {
                input.set_value(long, window, cx);
            });
        });
    });
    settle(cx);
    let (clamped, toggle) = cx.update(|window, _| {
        let disclosure = desktop_ui::rendered_node(window, "resource-description-disclosure");
        assert_eq!(disclosure.label(), Some("Show more"));
        assert_eq!(disclosure.expanded(), Some(false));
        let text = desktop_ui::rendered_node(window, "resource-description-summary");
        assert_eq!(
            text.label(),
            Some(long),
            "the label keeps the whole description"
        );
        (text.bounds().size.height, disclosure.bounds().center())
    });
    cx.simulate_click(toggle, gpui::Modifiers::default());
    settle(cx);
    cx.update(|window, _| {
        let disclosure = desktop_ui::rendered_node(window, "resource-description-disclosure");
        assert_eq!(disclosure.label(), Some("Show less"));
        assert_eq!(disclosure.expanded(), Some(true));
        let full = desktop_ui::rendered_node(window, "resource-description-summary")
            .bounds()
            .size
            .height;
        assert!(
            full > clamped,
            "Show more shows it all: {full:?} vs {clamped:?}"
        );
    });
}

#[gpui::test]
fn show_more_on_another_resource_expands_it_at_once(cx: &mut gpui::TestAppContext) {
    let long = "Use when reviewing a change: check correctness, clarity, naming, error \
                handling, tests that are missing, and anything that would surprise the next \
                reader of the code, then summarize what to fix first.";
    let long_detail = |id: &str| {
        let mut detail =
            desktop_app::resource_test_support::test_resource_detail(id, "revision", "Read me");
        let mut fields = (*detail.resource).clone();
        fields.description = long.into();
        detail.resource = domain::resource::Resource::try_from_fields(fields)
            .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));
        detail
    };
    let disclosure = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            let node = desktop_ui::rendered_node(window, "resource-description-disclosure");
            (node.expanded(), node.bounds().center())
        })
    };
    let (view, cx) = show_detail_pane(long_detail("resource-1"), cx);
    let (_, toggle) = disclosure(cx);
    cx.simulate_click(toggle, gpui::Modifiers::default());
    settle(cx);
    assert_eq!(disclosure(cx).0, Some(true));

    view.update_in(cx, |view, window, cx| {
        select_resource(view, "resource-2", None, cx);
        view.resource_route.update(cx, |route, cx| {
            route.replace_detail(long_detail("resource-2"), window, cx);
        });
    });
    settle(cx);
    let (expanded, toggle) = disclosure(cx);
    assert_eq!(expanded, Some(false), "another Resource opens clamped");
    cx.simulate_click(toggle, gpui::Modifiers::default());
    settle(cx);
    assert_eq!(disclosure(cx).0, Some(true), "one click shows it all");
}

fn drag_point(cx: &mut gpui::VisualTestContext, at: gpui::Point<gpui::Pixels>) {
    let moved = gpui::point(at.x + gpui::px(4.), at.y);
    cx.simulate_mouse_down(at, gpui::MouseButton::Left, gpui::Modifiers::default());
    cx.simulate_mouse_move(
        moved,
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::default(),
    );
    cx.simulate_mouse_up(moved, gpui::MouseButton::Left, gpui::Modifiers::default());
}

/// The test platform's `start_window_move` is `unimplemented!()`, so reaching it proves the
/// stretched title starts a window drag.
#[gpui::test]
#[should_panic(expected = "not implemented")]
fn dragging_the_resource_name_in_the_header_moves_the_window(cx: &mut gpui::TestAppContext) {
    let (_, cx) = show_detail_pane(detail_with_sources(&[]), cx);
    let at = cx.update(|window, _| {
        desktop_ui::rendered_node(window, "resource-name")
            .bounds()
            .center()
    });
    drag_point(cx, at);
}

#[gpui::test]
fn dragging_the_edit_button_with_drift_still_opens_editing(cx: &mut gpui::TestAppContext) {
    let (view, cx) = show_detail_pane(detail_with_sources(&[]), cx);
    let edit = cx.update(|window, _| {
        desktop_ui::rendered_node(window, "resource-edit-toggle")
            .bounds()
            .center()
    });
    drag_point(cx, edit);
    settle(cx);
    assert!(view.read_with(cx, |view, cx| inspector(view, cx).read(cx).editing()));
}

#[gpui::test]
fn dragging_the_name_editor_while_editing_does_not_move_the_window(cx: &mut gpui::TestAppContext) {
    let (view, cx) = show_detail_pane(detail_with_sources(&[]), cx);
    let edit = cx.update(|window, _| {
        desktop_ui::rendered_node(window, "resource-edit-toggle")
            .bounds()
            .center()
    });
    cx.simulate_click(edit, gpui::Modifiers::default());
    settle(cx);
    let editor = cx
        .debug_bounds("resource-name-editor")
        .unwrap_or_else(|| panic!("name editor is drawn"))
        .center();
    drag_point(cx, editor);
    settle(cx);
    assert!(view.read_with(cx, |view, cx| inspector(view, cx).read(cx).editing()));
}

#[gpui::test]
#[should_panic(expected = "not implemented")]
fn dragging_the_version_history_header_moves_the_window(cx: &mut gpui::TestAppContext) {
    let (view, cx) = show_detail_pane(detail_with_sources(&[]), cx);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.open_version_history(None, window, cx);
        });
    });
    settle(cx);
    let at = cx.update(|window, _| {
        desktop_ui::rendered_node(window, "version-history-title")
            .bounds()
            .center()
    });
    drag_point(cx, at);
}

#[gpui::test]
#[should_panic(expected = "not implemented")]
fn dragging_the_placeholder_header_moves_the_window(cx: &mut gpui::TestAppContext) {
    let (view, harness, cx) = mount(cx, Route::Skills, 0, ResourceDetailHarness::new);
    view.update(cx, |view, cx| {
        select_resource(view, "resource-1", Some(true), cx);
    });
    harness.update_in(cx, ResourceDetailHarness::detail);
    settle(cx);
    let close = cx.update(|window, _| {
        desktop_ui::rendered_node(window, "close-resource-details-loading").bounds()
    });
    drag_point(
        cx,
        gpui::point(close.left() - gpui::px(80.), close.center().y),
    );
}

#[gpui::test]
fn run_with_shows_each_line_and_asks_to_copy_the_one_clicked(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_route::detail_view::ResourceDetailEvent;
    use desktop_app::resource_test_support::{test_receipt, test_target};
    use domain::harness::HarnessId;
    use domain::installation::InstallationStatus;

    let mut detail =
        desktop_app::resource_test_support::test_resource_detail("resource-1", "revision", "Body");
    for (id, harness) in [
        ("claude", HarnessId::ClaudeCode),
        ("codex", HarnessId::Codex),
    ] {
        let target = test_target(&format!("target-{id}"), harness);
        detail.targets.push(target);
        detail.installation_receipts.push(test_receipt(
            id,
            harness,
            "/installed",
            InstallationStatus::InSync,
        ));
    }
    let (view, harness, cx) = mount(cx, Route::Skills, 0, ResourceDetailHarness::new);
    view.update_in(cx, |view, window, cx| {
        select_resource(view, "resource-1", Some(true), cx);
        view.resource_route
            .update(cx, |route, cx| route.replace_detail(detail, window, cx));
    });
    harness.update_in(cx, ResourceDetailHarness::detail);
    settle(cx);
    cx.update(|window, _| {
        for (index, text, who, copy) in [
            (
                0_usize,
                "/resource",
                "Claude Code",
                "Copy the command for Claude Code",
            ),
            (1, "$resource", "Codex", "Copy the command for Codex"),
        ] {
            let node = |id: &'static str| {
                gpui_base::test_support::find(window, &[], &(id, index).into())
                    .unwrap_or_else(|| panic!("{id} {index} is drawn"))
            };
            assert_eq!(node("resource-run-with-text").label(), Some(text));
            assert_eq!(node("resource-run-with-who").label(), Some(who));
            let button = node("resource-copy-run-with");
            assert_eq!(button.role(), Some(gpui::Role::Button));
            assert_eq!(button.label(), Some(copy));
        }
        assert!(!has(window, "resource-run-with-hint"));
        assert!(!has(window, "resource-not-delivered"));
    });

    let detail_view = harness.update_in(cx, ResourceDetailHarness::detail);
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    cx.update({
        let events = events.clone();
        |_, cx| {
            cx.subscribe(&detail_view, move |_, event: &ResourceDetailEvent, _| {
                events.borrow_mut().push(event.clone());
            })
            .detach();
        }
    });
    let second = cx.update(|window, _| {
        desktop_ui::rendered_node(window, ("resource-copy-run-with", 1_usize))
            .bounds()
            .center()
    });
    cx.simulate_click(second, gpui::Modifiers::none());
    settle(cx);
    assert_eq!(*events.borrow(), [ResourceDetailEvent::CopyRunWith(1)]);
}
