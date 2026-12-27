//! Tests for `setup_sources_view.rs`.

use super::*;
use crate::test_harness::{click, label_of};
use gpui::TestAppContext;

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
            let mut row = SourceRow::new(source(), SourceOrigin::Suggested);
            row.state = SourceState::Checking { add: false };
            view.rows.push(row);
            assert!(!bring_to_top(&mut view.rows, source()));
            let identity = view.rows[0].identity();
            view.apply_read(
                &identity,
                SetupSourceRead::Failed {
                    message: "Not found".to_owned(),
                    retryable: false,
                },
                window,
                cx,
            );
            assert_eq!(view.rows.len(), 1);
            assert_eq!(view.rows[0].origin, SourceOrigin::Typed);
            assert!(matches!(&view.rows[0].state, SourceState::Failed { message, .. } if message == "Not found"));
        });
    });
}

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
        row.state = SourceState::Failed {
            message: "Repository not found".to_owned(),
            retryable: false,
        };
        view.rows.push(row);
        cx.notify();
    });
    let name = view.read_with(cx, |view, _| visible_text(&view.rows[0].name()));
    assert_eq!(
        label_of(("setup-source-remove", 0usize), cx),
        Some(remove_label(&name))
    );
    click(("setup-source-remove", 0usize), cx);
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |view, _| view.rows.is_empty()),
        "the failed row left the list"
    );
}

#[gpui::test]
fn suggestions_that_could_not_be_read_are_tried_again_on_the_next_visit(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    // Without git, no suggestion can be read.
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = LibrarySessionController::unattached(window, cx);
        SetupSourcesView::new(library, cx)
    });
    cx.run_until_parked();
    let offered = |cx: &gpui::VisualTestContext| {
        view.read_with(cx, |view, _| (view.names(), view.to_suggest.len()))
    };
    assert_eq!(offered(cx), (vec![], 3), "none shows as failed");
    view.update_in(cx, |view, window, cx| {
        view.arrive(cx);
        view.suggest(window, cx);
    });
    assert_eq!(
        offered(cx),
        (
            suggested_sources()
                .iter()
                .map(|source| source.url.short_name())
                .collect(),
            0
        )
    );
}
