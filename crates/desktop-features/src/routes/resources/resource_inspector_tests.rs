use super::*;
use domain::resource::{RepresentationFormat, ResourceFields, ResourceFile};
use gpui::{Context, Render, TestAppContext, WindowOptions, div, prelude::*};
use gpui_component::text::SelectionFormat;

struct TestRoot {
    inspector: Entity<ResourceInspectorView>,
}

impl Render for TestRoot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[test]
fn content_kind_uses_the_entrypoint_media_type_before_the_filename() {
    assert_eq!(
        ResourceContentKind::from_media_type_or_format(
            Some("text/markdown"),
            RepresentationFormat::KitlingText,
            "README.txt"
        ),
        ResourceContentKind::Markdown
    );
    assert_eq!(
        ResourceContentKind::from_media_type_or_format(
            Some("application/json"),
            RepresentationFormat::KitlingMarkdown,
            "data.md"
        ),
        ResourceContentKind::Structured
    );
}

#[test]
fn preview_preserves_non_markdown_source_as_code() {
    assert_eq!(
        ResourceContentKind::Markdown.preview_text("---\nname: review\n---\n\n# Review\n"),
        "# Review\n"
    );
    assert_eq!(
        ResourceContentKind::PlainText.preview_text("---\nname: review\n---"),
        "```text\n---\nname: review\n---\n```"
    );
}

#[gpui::test]
fn preview_uses_one_document_item_and_selects_the_whole_document(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
        inspector.update(cx, |inspector, cx| {
            let content = "# First\n\nSecond paragraph\n\nThird paragraph\n";
            inspector.replace_preview(content, cx);

            assert_eq!(
                inspector.preview_scroll.item_count(),
                3,
                "the outer list should contain summary, one document, and no footer"
            );

            let content_text = inspector.content_text().clone();
            content_text.update(cx, TextViewState::select_all);
            assert_eq!(
                content_text.read(cx).selected_text(),
                "First\nSecond paragraph\nThird paragraph\n"
            );
        });
    });
}

#[gpui::test]
fn preview_parses_links_lists_and_fences_as_one_document(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
        inspector.update(cx, |inspector, cx| {
            let content = concat!(
                "Read the [guide][guide] for details.\n\n",
                "[guide]: https://example.com/guide\n\n",
                "- first item\n\n  continuation paragraph\n- second item\n\n",
                "~~~rust\nfirst line\n```\n\nsecond line\n~~~\n"
            );
            inspector.replace_preview(content, cx);

            assert_eq!(
                inspector.preview_scroll.item_count(),
                3,
                "Markdown syntax must remain in the single rendered document"
            );

            let content_text = inspector.content_text().clone();
            content_text.update(cx, |state, cx| {
                state.set_selection_format(SelectionFormat::Source, cx);
                state.select_all(cx);
            });
            assert_eq!(content_text.read(cx).selected_text(), content);

            content_text.update(cx, |state, cx| {
                state.set_selection_format(SelectionFormat::Plain, cx);
                state.select_all(cx);
            });
            let selected = content_text.read(cx).selected_text();
            assert!(selected.contains("Read the guide for details."));
            assert!(selected.contains("continuation paragraph"));
            assert!(selected.contains("first line"));
            assert!(selected.contains("second line"));
        });
    });
}

#[gpui::test]
fn refreshing_preview_preserves_scroll_anchor(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
        inspector.update(cx, |inspector, cx| {
            let content = "# Heading\n\nFirst paragraph\n\nSecond paragraph\n\nLast paragraph\n";
            inspector.replace_preview(content, cx);
            let content_text = inspector.content_text().clone();
            content_text.update(cx, TextViewState::select_all);
            let selected = content_text.read(cx).selected_text();
            let anchor = gpui::ListOffset {
                item_ix: 2,
                offset_in_item: px(12.),
            };
            inspector.preview_scroll.scroll_to(anchor);
            inspector.replace_preview(content, cx);
            assert_eq!(
                inspector.preview_scroll.logical_scroll_top().item_ix,
                anchor.item_ix
            );
            assert_eq!(
                inspector.preview_scroll.logical_scroll_top().offset_in_item,
                anchor.offset_in_item
            );
            assert_eq!(content_text.read(cx).selected_text(), selected);

            inspector.replace_preview(
                "# Changed heading\n\nFirst paragraph\n\nSecond paragraph\n\nLast paragraph\n",
                cx,
            );
            assert_eq!(
                inspector.preview_scroll.logical_scroll_top().item_ix,
                anchor.item_ix
            );
            assert_eq!(
                inspector.preview_scroll.logical_scroll_top().offset_in_item,
                anchor.offset_in_item
            );
        });
    });
}

#[gpui::test]
fn removing_preview_footer_clamps_scroll_to_the_document_end(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
        inspector.update(cx, |inspector, cx| {
            let long_content = "x".repeat(70 * 1024);
            inspector.replace_preview(&long_content, cx);
            assert!(inspector.content_truncated);
            assert_eq!(inspector.preview_scroll.item_count(), 4);

            inspector.preview_scroll.scroll_to(gpui::ListOffset {
                item_ix: 3,
                offset_in_item: px(12.),
            });
            inspector.replace_preview("# Short", cx);

            assert!(!inspector.content_truncated);
            assert_eq!(inspector.preview_scroll.item_count(), 3);
            let anchor = inspector.preview_scroll.logical_scroll_top();
            assert_eq!(anchor.item_ix, 3);
            assert_eq!(anchor.offset_in_item, px(0.));
        });
    });
}

#[gpui::test]
fn preview_rebuilds_after_format_changes_and_clear(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
        inspector.update(cx, |inspector, cx| {
            inspector.replace_preview("# Heading", cx);
            inspector.content_kind = ResourceContentKind::PlainText;
            inspector.replace_preview("# Heading", cx);
            assert_eq!(inspector.preview_scroll.item_count(), 3);
            let content_text = inspector.content_text().clone();
            content_text.update(cx, TextViewState::select_all);
            assert_eq!(content_text.read(cx).selected_text(), "# Heading\n");

            inspector.clear_detail(cx);
            inspector.replace_preview("# Heading", cx);
            assert_eq!(inspector.preview_scroll.item_count(), 3);
            let content_text = inspector.content_text().clone();
            content_text.update(cx, TextViewState::select_all);
            assert_eq!(content_text.read(cx).selected_text(), "Heading\n");
        });
    });
}

#[gpui::test]
fn preview_state_is_reused_when_content_changes(cx: &mut TestAppContext) {
    let window = cx
        .update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
                cx.new(|_| TestRoot { inspector })
            })
        })
        .unwrap_or_else(|error| panic!("test window should open: {error}"));
    let root = cx
        .update(|cx| window.root(cx))
        .unwrap_or_else(|error| panic!("test root should exist: {error}"));
    let inspector = cx.update(|cx| root.read(cx).inspector.clone());
    let initial_preview_id = cx.update(|cx| inspector.read(cx).content_text().entity_id());

    inspector.update(cx, |inspector, cx| {
        inspector.replace_preview("# Updated", cx);
        assert_eq!(inspector.content_text().entity_id(), initial_preview_id);
    });
}

#[gpui::test]
fn rehydrating_preview_preserves_local_content_and_restores_content_kind(cx: &mut TestAppContext) {
    let window = cx
        .update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
                cx.new(|_| TestRoot { inspector })
            })
        })
        .unwrap_or_else(|error| panic!("test window should open: {error}"));
    let root = cx
        .update(|cx| window.root(cx))
        .unwrap_or_else(|error| panic!("test root should exist: {error}"));
    let inspector = cx.update(|cx| root.read(cx).inspector.clone());
    let mut detail = desktop_app::resource_test_support::test_resource_detail(
        "resource:remote",
        "revision:remote",
        "Remote text",
    );
    detail.resource = Resource::try_from_fields(ResourceFields {
        format: RepresentationFormat::KitlingText,
        entrypoint_path: "README.txt".into(),
        files: vec![ResourceFile {
            relative_path: "README.txt".into(),
            digest: detail.resource.bundle_digest.to_string(),
            size: 11,
            media_type: "text/plain".into(),
            executable: false,
        }],
        ..(*detail.resource).clone()
    })
    .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));

    cx.update_window(window.into(), |_, window, cx| {
        inspector.update(cx, |inspector, cx| {
            AnyInputState::from(inspector.content.clone()).set_value("# Local content", window, cx);
            inspector.clear_detail(cx);
            inspector.rehydrate_preview(&detail, cx);

            assert_eq!(
                inspector.content.read(cx).value().as_ref(),
                "# Local content"
            );
            assert_eq!(inspector.content_kind(), ResourceContentKind::PlainText);
            let preview = inspector.content_text().clone();
            preview.update(cx, |preview, cx| {
                preview.select_all(cx);
                assert!(preview.selected_text().contains("Local content"));
                assert!(!preview.selected_text().contains("Remote text"));
            });
        });
    })
    .unwrap_or_else(|error| panic!("test window should update: {error}"));
}

#[gpui::test]
fn edit_and_done_are_idempotent(cx: &mut TestAppContext) {
    let window = cx
        .update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
                cx.new(|_| TestRoot { inspector })
            })
        })
        .unwrap_or_else(|error| panic!("test window should open: {error}"));
    let root = cx
        .update(|cx| window.root(cx))
        .unwrap_or_else(|error| panic!("test root should exist: {error}"));
    let inspector = cx.update(|cx| root.read(cx).inspector.clone());

    cx.update_window(window.into(), |_, window, cx| {
        inspector.update(cx, |inspector, cx| {
            inspector.start_editing(window, cx);
            assert!(inspector.editing());

            inspector.start_editing(window, cx);
            assert!(inspector.editing());

            inspector.finish_editing(cx);
            assert!(!inspector.editing());

            inspector.finish_editing(cx);
            assert!(!inspector.editing());
        });
    })
    .unwrap_or_else(|error| panic!("test window should update: {error}"));
}

#[gpui::test]
fn saved_feedback_expires_for_the_current_resource_only(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
        inspector.update(cx, |inspector, cx| {
            inspector.show_saved_feedback(cx);
            assert!(inspector.saved_feedback());
            let first_generation = inspector.saved_feedback_generation;

            inspector.show_saved_feedback(cx);
            inspector.expire_saved_feedback(first_generation, cx);
            assert!(inspector.saved_feedback());

            let current_generation = inspector.saved_feedback_generation;
            inspector.expire_saved_feedback(current_generation, cx);
            assert!(!inspector.saved_feedback());

            inspector.show_saved_feedback(cx);
            inspector.clear_detail(cx);
            assert!(!inspector.saved_feedback());
        });
    });
}

#[gpui::test]
fn copied_feedback_expires_for_the_current_resource_only(cx: &mut TestAppContext) {
    use desktop_ui::primitives::copy::COPIED_DURATION;
    let cx = cx.add_empty_window();
    let inspector = cx.update(|window, cx| cx.new(|cx| ResourceInspectorView::new(window, cx)));
    let copied = |cx: &mut gpui::VisualTestContext| {
        cx.run_until_parked();
        cx.update(|_, cx| inspector.read(cx).invocation_copied(1))
    };
    cx.update(|_, cx| {
        inspector.update(cx, |inspector, cx| inspector.show_invocation_copied(1, cx));
    });
    assert!(copied(cx));
    assert!(
        !cx.update(|_, cx| inspector.read(cx).invocation_copied(0)),
        "only the copied line confirms"
    );

    cx.executor().advance_clock(COPIED_DURATION / 2);
    cx.update(|_, cx| {
        inspector.update(cx, |inspector, cx| {
            inspector.leave_detail();
            assert!(!inspector.invocation_copied(1));
            inspector.show_invocation_copied(1, cx);
        });
    });
    cx.executor().advance_clock(COPIED_DURATION / 2);
    assert!(
        copied(cx),
        "the earlier Resource's timer ended the current confirmation"
    );

    cx.executor().advance_clock(COPIED_DURATION / 2);
    assert!(!copied(cx));
}

#[gpui::test]
fn closing_detail_clears_input_entities(cx: &mut TestAppContext) {
    let window = cx
        .update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
                cx.new(|_| TestRoot { inspector })
            })
        })
        .unwrap_or_else(|error| panic!("test window should open: {error}"));
    let root = cx
        .update(|cx| window.root(cx))
        .unwrap_or_else(|error| panic!("test root should exist: {error}"));
    let inspector = cx.update(|cx| root.read(cx).inspector.clone());

    cx.update_window(window.into(), |_, window, cx| {
        inspector.update(cx, |inspector, cx| {
            AnyInputState::from(inspector.name.clone()).set_value("Name", window, cx);
            AnyInputState::from(inspector.description.clone()).set_value("Description", window, cx);
            AnyInputState::from(inspector.content.clone()).set_value("body", window, cx);
            inspector.clear_detail_inputs(window, cx);

            assert!(inspector.name.read(cx).value().is_empty());
            assert!(inspector.description.read(cx).value().is_empty());
            assert!(inspector.content.read(cx).value().is_empty());
        });
    })
    .unwrap_or_else(|error| panic!("test window should update: {error}"));
}

#[gpui::test]
fn preview_leaves_out_an_opening_title_that_repeats_the_name(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|window, cx| {
        let inspector = cx.new(|cx| ResourceInspectorView::new(window, cx));
        inspector.update(cx, |inspector, cx| {
            inspector.set_field_value(ResourceInspectorField::Name, "Code Review", window, cx);
            inspector.replace_preview("# Code Review\n\nReview the change.\n", cx);
            assert_eq!(
                inspector.rendered_preview().as_ref(),
                "Review the change.\n"
            );

            inspector.replace_preview("# Checklist\n\nReview the change.\n", cx);
            assert_eq!(
                inspector.rendered_preview().as_ref(),
                "# Checklist\n\nReview the change.\n"
            );
        });
    });
}
