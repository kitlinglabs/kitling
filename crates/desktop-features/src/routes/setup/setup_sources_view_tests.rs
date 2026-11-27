//! Tests for `setup_sources_view.rs`.

use super::*;
use crate::routes::discover::discover_search::tests::repository;
use gpui::TestAppContext;
use runtime::discovery::DirectoryEntry;

/// The suggestions come from the directory Discover already read off the foreground, so the
/// page does not parse it again.
#[gpui::test]
fn suggestions_reuse_the_directory_discover_read(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let window = cx.add_empty_window();
    let view = window.update(|window, cx| {
        let library = LibrarySessionController::unattached(window, cx);
        let picks = library.read(cx).discover_picks().clone();
        picks.update(cx, |picks, cx| {
            picks.receive_directory(
                vec![Arc::new(DirectoryEntry {
                    installs: Some(5),
                    ..repository("acme", "tools", "")
                })],
                cx,
            );
        });
        cx.new(|cx| SetupSourcesView::new(library, cx))
    });
    window.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.suggest(window, cx);
            let suggested = view
                .rows
                .iter()
                .map(|row| row.source.url.identity())
                .collect::<Vec<_>>();
            assert_eq!(suggested, ["github.com/acme/tools"]);
        });
    });
}

/// Typing a suggestion's address while its preview is still read makes it the person's own:
/// the preview failing then says why on the row, rather than dropping it.
#[gpui::test]
fn typing_a_suggestion_being_read_keeps_it_when_the_read_fails(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let window = cx.add_empty_window();
    let view = window.update(|window, cx| {
        let library = LibrarySessionController::unattached(window, cx);
        cx.new(|cx| SetupSourcesView::new(library, cx))
    });
    #[expect(clippy::expect_used, reason = "a fixed address that always parses")]
    let source = || {
        ProposedSource::parse("https://github.com/acme/tools", None, None)
            .expect("a GitHub address")
    };
    window.update(|window, cx| {
        view.update(cx, |view, cx| {
            let mut row = SourceRow::new(source(), SourceOrigin::Popular);
            row.state = SourceState::Checking { add: false };
            view.rows.push(row);
            assert!(!bring_to_top(&mut view.rows, source()));
            let identity = view.rows[0].identity();
            view.apply_read(
                &identity,
                SetupSourceRead::Failed("Not found".to_owned()),
                window,
                cx,
            );
            assert_eq!(view.rows.len(), 1);
            assert_eq!(view.rows[0].origin, SourceOrigin::Typed);
            assert!(matches!(&view.rows[0].state, SourceState::Failed(message) if message == "Not found"));
        });
    });
}

fn draw(cx: &mut gpui::VisualTestContext) {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn click(cx: &mut gpui::VisualTestContext, id: impl Into<gpui::ElementId>) {
    let id = id.into();
    draw(cx);
    let bounds = cx.update(|window, _| desktop_ui::rendered_node(window, id).bounds());
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}

fn label(cx: &mut gpui::VisualTestContext, id: impl Into<gpui::ElementId>) -> Option<String> {
    let id = id.into();
    draw(cx);
    cx.update(|window, _| {
        desktop_ui::rendered_node(window, id)
            .label()
            .map(str::to_owned)
    })
}

/// A typed source that failed offers Remove beside Try again; Remove takes it off the list.
#[gpui::test]
fn a_failed_row_can_be_removed(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = LibrarySessionController::unattached(window, cx);
        SetupSourcesView::new(library, cx)
    });
    #[expect(clippy::expect_used, reason = "a fixed address that always parses")]
    let source = ProposedSource::parse("https://github.com/acme/tools", None, None)
        .expect("a GitHub address");
    view.update(cx, |view, cx| {
        let mut row = SourceRow::new(source, SourceOrigin::Typed);
        row.state = SourceState::Failed("Repository not found".to_owned());
        view.rows.push(row);
        cx.notify();
    });
    let name = view.read_with(cx, |view, _| visible_text(&view.rows[0].name()));
    assert_eq!(
        label(cx, ("setup-source-remove", 0usize)),
        Some(remove_label(&name))
    );
    click(cx, ("setup-source-remove", 0usize));
    assert!(
        view.read_with(cx, |view, _| view.rows.is_empty()),
        "the failed row left the list"
    );
}

fn replaced(name: &str) -> crate::routes::library::library_session_controller::one_click::Replaced {
    crate::routes::library::library_session_controller::one_click::Replaced {
        resource_id: desktop_app::test_id::<domain::identifiers::ResourceId>(name),
        name: name.to_owned(),
        before: None,
        installed: None,
    }
}

/// A move that ended with failures says so on Setup's Move into Kitling row, in place: how many
/// moved and couldn't, Show details listing each with why, and Try again for only those. Undo
/// replace for what it replaced sits beside Show details, and stays offered across Try again.
#[gpui::test]
fn a_move_summary_is_said_on_the_move_row(cx: &mut TestAppContext) {
    use crate::routes::discover::discover_presenters::PluginOffer;
    use crate::routes::library::harness_plugins::{QueueFailure, QueueMoved, QueueSummary};
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = LibrarySessionController::unattached(window, cx);
        SetupSourcesView::new(library, cx)
    });
    let offer = PluginOffer {
        plugin: "missing".to_owned(),
        repository: "kitling.invalid/acme/plugins".to_owned(),
        has: vec![domain::harness::HarnessId::ClaudeCode],
        missing: vec![domain::harness::HarnessId::Codex],
        ids: Vec::new(),
        installed_copy: None,
    };
    let plugins = view.read_with(cx, |view, cx| {
        view.library.read(cx).harness_plugins().clone()
    });
    plugins.update(cx, |plugins, cx| {
        plugins.set_summary(
            Some(QueueSummary {
                moving: true,
                total: 2,
                moved: vec![QueueMoved {
                    plugin: "release-tools".to_owned(),
                    whole: true,
                }],
                kept: 0,
                failed: vec![QueueFailure {
                    offer,
                    line: "Couldn't find this plugin".to_owned(),
                }],
                replaced: vec![replaced("study")],
            }),
            cx,
        );
    });
    draw(cx);
    assert!(
        cx.update(|window, _| {
            gpui_base::test_support::find(
                window,
                &[],
                &gpui::ElementId::from("setup-move-failures"),
            )
            .is_none()
        }),
        "the failures stay folded until asked"
    );
    assert_eq!(
        label(cx, "setup-move-retry").as_deref(),
        Some("Try the 1 that couldn't move again")
    );
    assert_eq!(
        label(cx, "setup-move-undo-replace").as_deref(),
        Some(UNDO_REPLACE)
    );
    click(cx, "setup-move-details");
    assert_eq!(
        label(cx, ("setup-move-failure", 0usize)).as_deref(),
        Some("missing: Couldn't find this plugin")
    );
    assert_eq!(
        label(cx, ("setup-move-moved", 0usize)).as_deref(),
        Some("release-tools: Moved")
    );
    click(cx, "setup-move-retry");
    // Without the app's git it fails again at once: only that one was tried, the one that
    // moved before still counts, and what the first move replaced is still offered for Undo
    // replace.
    let summary = plugins.read_with(cx, |plugins, _| plugins.summary().cloned());
    assert_eq!(
        summary.as_ref().map(QueueSummary::line).as_deref(),
        Some("Moved 1 of 2 · 1 couldn't move · study replaced")
    );
    assert_eq!(
        label(cx, "setup-move-undo-replace").as_deref(),
        Some(UNDO_REPLACE)
    );
}

/// A move that replaced some of the person's own, with nothing failed, offers Undo replace as
/// the Move into Kitling row's action.
#[gpui::test]
fn a_move_that_replaced_yours_offers_undo_replace_on_the_move_row(cx: &mut TestAppContext) {
    use crate::routes::library::harness_plugins::QueueSummary;
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = LibrarySessionController::unattached(window, cx);
        SetupSourcesView::new(library, cx)
    });
    let plugins = view.read_with(cx, |view, cx| {
        view.library.read(cx).harness_plugins().clone()
    });
    let summary = QueueSummary {
        moving: true,
        total: 1,
        moved: vec![crate::routes::library::harness_plugins::QueueMoved {
            plugin: "release-tools".to_owned(),
            whole: true,
        }],
        kept: 0,
        failed: Vec::new(),
        replaced: vec![replaced("study")],
    };
    plugins.update(cx, |plugins, cx| plugins.set_summary(Some(summary), cx));
    assert_eq!(
        label(cx, "setup-move-undo-replace").as_deref(),
        Some(UNDO_REPLACE)
    );
    draw(cx);
    let row_has = |cx: &mut gpui::VisualTestContext, id: &'static str| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &gpui::ElementId::from(id)).is_some()
        })
    };
    assert!(!row_has(cx, "setup-move-retry"), "nothing failed");

    // A replaced skill with no version to go back to: Undo replace says it couldn't, and is
    // offered again.
    click(cx, "setup-move-undo-replace");
    assert_eq!(
        plugins.read_with(cx, |plugins, _| plugins.undo()),
        UndoReplace::Failed
    );
    assert!(row_has(cx, "setup-move-undo-replace"));
}
