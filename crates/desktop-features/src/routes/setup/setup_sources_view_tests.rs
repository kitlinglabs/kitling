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
