use super::fields::{description_tab_navigation, draft_status, tags_tab_navigation};
use super::*;
use desktop_app::resource_edit_session::drafts::DraftPersistence;
use desktop_ui::primitives::status::Tone as StatusTone;
use domain::resource::{InvocationPolicy, ResourceKind};

#[gpui::test]
fn description_tab_moves_focus_without_editing_multiline_text(cx: &mut gpui::TestAppContext) {
    use gpui::FocusHandle;
    use gpui_component::input::TextareaState;
    struct DescriptionHarness {
        before: FocusHandle,
        description: Entity<TextareaState>,
        after: FocusHandle,
    }
    impl Render for DescriptionHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let focus = self.description.read(cx).focus_handle(cx);
            div()
                .id("editor")
                .tab_group()
                .key_context("CreateResourceEditor")
                .child(
                    div()
                        .id("before")
                        .track_focus(&self.before)
                        .tab_stop(true)
                        .child("Name"),
                )
                .child(
                    div()
                        .id("description")
                        .track_focus(&focus)
                        .key_context("CreateResourceDescriptionInput")
                        .map(|input| {
                            description_tab_navigation(
                                input,
                                self.before.clone(),
                                self.after.clone(),
                            )
                        })
                        .child(self.description.clone()),
                )
                .child(
                    div()
                        .id("after")
                        .track_focus(&self.after)
                        .tab_stop(true)
                        .child("Tags"),
                )
        }
    }
    cx.update(crate::verify::mount::init);
    // The shipped shortcuts must not claim Tab before Description's focus navigation.
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (harness, cx) = cx.add_window_view(|window, cx| DescriptionHarness {
        before: cx.focus_handle(),
        description: cx.new(|cx| TextareaState::new(window, cx)),
        after: cx.focus_handle(),
    });
    for (key, forwards) in [("tab", true), ("shift-tab", false)] {
        cx.update(|window, cx| {
            let input = harness.read(cx).description.clone();
            input.update(cx, |input, cx| input.focus(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes(key);
        cx.update(|window, cx| {
            let harness = harness.read(cx);
            assert!(
                harness.description.read(cx).value().is_empty(),
                "Tab must not edit Description"
            );
            assert!(
                if forwards {
                    &harness.after
                } else {
                    &harness.before
                }
                .is_focused(window),
                "Tab must move to the adjacent field"
            );
        });
    }
}

#[gpui::test]
fn tab_leaves_the_harness_instructions_without_editing_them(cx: &mut gpui::TestAppContext) {
    use crate::actions::ShowSettings;
    use crate::shell::navigation::SettingsPage;
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use domain::harness::HarnessId;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.show_settings(&ShowSettings, window, cx);
        view.set_settings_page(SettingsPage::Harnesses, window, cx);
    });
    let editor = view.update_in(
        cx,
        crate::shell::desktop_shell::KitlingDesktop::resource_editor,
    );
    editor.update_in(cx, |editor, window, cx| {
        editor.add_harness_instruction(HarnessId::Codex, window, cx);
    });
    settle_library(cx);
    let content = editor.read_with(cx, |editor, cx| editor.state().read(cx).content.clone());
    content.update_in(cx, |content, window, cx| {
        content.set_value("Explain changes plainly.", window, cx);
    });
    settle_library(cx);
    for key in ["tab", "shift-tab"] {
        cx.update(|window, cx| {
            content.update(cx, |content, cx| content.focus(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes(key);
        settle_library(cx);
        cx.update(|window, cx| {
            assert_eq!(
                content.read(cx).value().as_str(),
                "Explain changes plainly.",
                "{key} must not edit the instructions"
            );
            assert!(
                !content.read(cx).focus_handle(cx).is_focused(window),
                "{key} must move focus out of the instructions"
            );
        });
    }
}

#[gpui::test]
fn harness_instructions_show_their_length_as_you_type(cx: &mut gpui::TestAppContext) {
    use crate::actions::ShowInstructions;
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use desktop_ui::rendered_node;
    use domain::harness::HarnessId;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.show_instructions(&ShowInstructions, window, cx);
    });
    let editor = view.update_in(
        cx,
        crate::shell::desktop_shell::KitlingDesktop::resource_editor,
    );
    editor.update_in(cx, |editor, window, cx| {
        editor.add_harness_instruction(HarnessId::Codex, window, cx);
    });
    settle_library(cx);
    let content = editor.read_with(cx, |editor, cx| editor.state().read(cx).content.clone());
    let line = "Explain changes plainly.";
    let tokens = |lines: usize| {
        crate::routes::usage::usage_presenters::tokens_label(domain::tokens::approximate_tokens(
            &vec![line; lines].join("\n"),
        ))
    };
    for (lines, expected, long) in [
        (3, format!("3 lines, ~{}", tokens(3)), false),
        (212, format!("212 lines, ~{}", tokens(212)), true),
    ] {
        content.update_in(cx, |content, window, cx| {
            content.replace_all(vec![line; lines].join("\n"), window, cx);
        });
        settle_library(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(
                rendered_node(window, "instruction-length").label(),
                Some(expected.as_str())
            );
            assert_eq!(
                gpui_base::test_support::find(window, &[], &"instruction-long".into()).is_some(),
                long,
                "a long file says what it costs"
            );
        });
    }
}

#[gpui::test]
fn tags_shift_tab_focuses_description_without_changing_tags(cx: &mut gpui::TestAppContext) {
    use gpui_component::input::{InputState, TextareaState};
    struct TagsHarness {
        description: Entity<TextareaState>,
        tags: Entity<InputState>,
    }
    impl Render for TagsHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let previous = self.description.read(cx).focus_handle(cx);
            let tags_focus = self.tags.read(cx).focus_handle(cx);
            div()
                .id("editor")
                .tab_group()
                .key_context("CreateResourceEditor")
                .child(self.description.clone())
                .child(
                    tags_tab_navigation(div().id("tags").track_focus(&tags_focus), previous)
                        .child(self.tags.clone()),
                )
        }
    }
    cx.update(crate::verify::mount::init);
    let (harness, cx) = cx.add_window_view(|window, cx| TagsHarness {
        description: cx.new(|cx| TextareaState::new(window, cx)),
        tags: cx.new(|cx| InputState::new(window, cx)),
    });
    cx.update(|window, cx| {
        let tags = harness.read(cx).tags.clone();
        tags.update(cx, |tags, cx| {
            tags.set_value("preserved", window, cx);
            tags.focus(window, cx);
        });
        window.draw(cx).clear(cx);
    });
    cx.simulate_keystrokes("shift-tab");
    cx.update(|window, cx| {
        let harness = harness.read(cx);
        assert!(
            harness
                .description
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        );
        assert_eq!(harness.tags.read(cx).value().as_str(), "preserved");
    });
}

#[test]
fn dirty_draft_is_reported_as_unsaved() {
    assert_eq!(
        draft_status(
            Some(&ResourceAuthoringIntent::Update {
                resource_id: desktop_app::test_id("resource:review"),
                expected_head_revision_id: desktop_app::test_id::<domain::identifiers::RevisionId>(
                    "revision"
                ),
                base_bundle_digest: "digest".to_owned(),
                invocation_policy: InvocationPolicy::default(),
            }),
            DraftPersistence::Dirty,
        ),
        ("Unsaved changes", StatusTone::Warning)
    );
}

#[test]
fn create_editor_is_not_reported_as_saved_before_commit() {
    assert_eq!(
        draft_status(
            Some(&ResourceAuthoringIntent::Create),
            DraftPersistence::Clean
        ),
        ("Not saved", StatusTone::Neutral)
    );
}

struct BodyHost(Entity<ResourceEditorBodyView>);

impl Render for BodyHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            self.0
                .clone()
                .cached(gpui::StyleRefinement::default().size_full()),
        )
    }
}

#[gpui::test]
fn the_draft_badge_follows_content_edits_made_while_previewing(cx: &mut gpui::TestAppContext) {
    use crate::routes::resource_editor::state::{EditorDraft, EditorSurface};
    use gpui_component::input::InputEvent;

    cx.update(crate::verify::mount::init);
    let desktop_window = cx.add_window(crate::test_harness::desktop);
    let controller = desktop_window
        .update(
            cx,
            crate::shell::desktop_shell::KitlingDesktop::resource_editor,
        )
        .unwrap_or_else(|error| panic!("desktop window should update: {error}"));
    let editor = controller.read_with(cx, |controller, _| controller.state().clone());
    let weak_controller = controller.downgrade();
    let body_editor = editor.clone();
    let (_host, cx) = cx.add_window_view(move |_, cx| {
        BodyHost(cx.new(|cx| {
            ResourceEditorBodyView::new(
                weak_controller,
                &body_editor,
                ResourceEditorMode::EditSheet,
                ResourceEditorHost::Overlay,
                cx,
            )
        }))
    });
    let base = EditorDraft {
        name: "Review".into(),
        content: "# Review".into(),
        ..EditorDraft::empty(ResourceKind::Skill)
    };
    cx.update(|window, cx| {
        editor.update(cx, |state, cx| {
            assert!(state.start_editor(
                ResourceAuthoringIntent::Update {
                    resource_id: desktop_app::test_id("resource:review"),
                    expected_head_revision_id: desktop_app::test_id::<
                        domain::identifiers::RevisionId,
                    >("revision"),
                    base_bundle_digest: "digest".to_owned(),
                    invocation_policy: InvocationPolicy::default(),
                },
                &base,
                window,
                cx,
            ));
            state.set_draft_id(desktop_app::test_id("draft:review"));
            state.set_surface(EditorSurface::Preview, window, cx);
        });
    });
    let content = editor.read_with(cx, |state, _| state.content.clone());
    let mut edit_content = |text: &str| {
        content.update_in(cx, |input, window, cx| {
            input.set_value(text.to_owned(), window, cx);
            cx.emit(InputEvent::Change);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, "editor-draft-status")
                .label()
                .map(str::to_owned)
        })
    };
    assert_eq!(
        edit_content("# Review").as_deref(),
        Some("Draft save failed"),
        "with no Library, settling the stored draft fails and says so"
    );
    assert_eq!(
        edit_content("# Review!").as_deref(),
        Some("Unsaved changes"),
        "the first edit shows unsaved changes"
    );
    for text in ["# Review!!", "# Review!!!", "# Review!!!!"] {
        assert_eq!(
            edit_content(text).as_deref(),
            Some("Unsaved changes"),
            "a further edit stays dirty"
        );
    }
    assert_eq!(
        edit_content("# Review").as_deref(),
        Some("Draft save failed"),
        "returning to the saved text settles the local draft again"
    );
    assert_eq!(
        editor.read_with(cx, |state, _| state.draft_error()),
        Some("Your Library is busy. The local draft was not cleared.".into()),
        "the reverted edit asks to clear the stored draft (this test has no Library)"
    );
}

#[gpui::test]
fn is_dirty_tracks_edits_and_reverts_in_every_input(cx: &mut gpui::TestAppContext) {
    use crate::routes::resource_editor::state::EditorDraft;

    cx.update(crate::verify::mount::init);
    let desktop_window = cx.add_window(crate::test_harness::desktop);
    let controller = desktop_window
        .update(
            cx,
            crate::shell::desktop_shell::KitlingDesktop::resource_editor,
        )
        .unwrap_or_else(|error| panic!("desktop window should update: {error}"));
    let editor = controller.read_with(cx, |controller, _| controller.state().clone());
    let base = EditorDraft {
        name: "Review".into(),
        description: "Checks diffs".into(),
        tags: "rust, ui".into(),
        content: "# Review".into(),
        ..EditorDraft::empty(ResourceKind::Skill)
    };
    desktop_window
        .update(cx, |_, window, cx| {
            editor.update(cx, |state, cx| {
                assert!(state.start_editor(
                    ResourceAuthoringIntent::Update {
                        resource_id: desktop_app::test_id("resource:review"),
                        expected_head_revision_id: desktop_app::test_id::<
                            domain::identifiers::RevisionId,
                        >("revision"),
                        base_bundle_digest: "digest".to_owned(),
                        invocation_policy: InvocationPolicy::default(),
                    },
                    &base,
                    window,
                    cx,
                ));
            });
        })
        .unwrap_or_else(|error| panic!("desktop window should update: {error}"));
    let is_dirty_after = |cx: &mut gpui::TestAppContext, draft: &EditorDraft| {
        desktop_window
            .update(cx, |_, window, cx| {
                editor.update(cx, |state, cx| state.set_values(draft, window, cx));
                editor.read(cx).is_dirty(cx)
            })
            .unwrap_or_else(|error| panic!("desktop window should update: {error}"))
    };
    assert!(!is_dirty_after(cx, &base), "the baseline is clean");
    for edited in [
        EditorDraft {
            name: "Review!".into(),
            ..base.clone()
        },
        EditorDraft {
            description: String::new(),
            ..base.clone()
        },
        EditorDraft {
            tags: "rust".into(),
            ..base.clone()
        },
        EditorDraft {
            content: "# Review\n".into(),
            ..base.clone()
        },
    ] {
        assert!(is_dirty_after(cx, &edited), "{edited:?} is dirty");
        assert!(!is_dirty_after(cx, &base), "reverting {edited:?} is clean");
    }
    let reformatted_tags = EditorDraft {
        tags: " rust ,ui, ".into(),
        ..base.clone()
    };
    assert!(
        !is_dirty_after(cx, &reformatted_tags),
        "tag text that parses to the saved tags is clean"
    );
}

#[gpui::test]
fn new_resource_sheet_tab_leaves_instructions_to_cancel(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library, settle_library, topmost_sheet};
    use gpui::AppContext as _;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_view, cx) = open_library(cx, &library);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::NewResource), cx));
    settle_library(cx);
    let sheet = topmost_sheet(cx).unwrap_or_else(|| panic!("New resource sheet open"));
    let (viewport, inst_bounds) = cx
        .cx
        .update_window(sheet, |_, window, _| {
            let b = gpui_base::test_support::snapshots(window)
                .into_iter()
                .find(|node| node.label() == Some("Instructions"))
                .unwrap_or_else(|| panic!("Instructions rendered"))
                .bounds();
            (window.viewport_size(), b)
        })
        .unwrap_or_else(|error| panic!("read Instructions bounds: {error}"));
    let center = inst_bounds.center();
    let _ = cx.cx.update_window(sheet, |_, window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: center,
                button: gpui::MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        window.dispatch_event(
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                position: center,
                button: gpui::MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
    });
    settle_library(cx);
    let before = cx
        .cx
        .update_window(sheet, |_, window, _| {
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .filter(|node| node.focused() == Some(true))
                .map(|node| format!("{:?}:{:?}", node.role(), node.label()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|error| panic!("read focused before tab: {error}"));
    cx.simulate_keystrokes("tab");
    settle_library(cx);
    let after = cx
        .cx
        .update_window(sheet, |_, window, _| {
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .filter(|node| node.focused() == Some(true))
                .map(|node| format!("{:?}:{:?}", node.role(), node.label()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|error| panic!("read focused after tab: {error}"));
    assert_eq!(
        after,
        vec!["Some(Button):Some(\"Cancel\")"],
        "viewport={viewport:?} inst_bounds={inst_bounds:?} before={before:?} after={after:?}"
    );
}

/// Two nodes at one path share an accessibility id, and only the first reaches `VoiceOver`.
#[gpui::test]
fn each_field_error_is_its_own_accessibility_node(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{TempLibrary, click, open_library, settle_library, topmost_sheet};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (_view, cx) = open_library(cx, &library);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::NewResource), cx));
    settle_library(cx);
    click("create-resource", cx);
    settle_library(cx);
    let sheet = topmost_sheet(cx).unwrap_or_else(|| panic!("New resource sheet open"));
    let mut alerts = cx
        .cx
        .update_window(sheet, |_, window, cx| {
            window.draw(cx).clear(cx);
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .filter(|node| node.role() == Some(gpui::Role::Alert))
                .map(|node| {
                    (
                        node.label().map(str::to_owned),
                        format!("{:?}", node.path()),
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|error| panic!("read the errors: {error}"));
    alerts.sort();
    let labels: Vec<_> = alerts.iter().map(|(label, _)| label.as_deref()).collect();
    assert_eq!(
        labels,
        [
            Some(super::state::DESCRIPTION_REQUIRED),
            Some(super::state::NAME_TOO_SHORT)
        ]
    );
    assert_ne!(alerts[0].1, alerts[1].1);
}

#[gpui::test]
fn the_kind_menu_changes_the_draft_and_hands_over_to_contexts(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{TempLibrary, click, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::NewResource), cx));
    settle_library(cx);
    let editor = view.update_in(
        cx,
        crate::shell::desktop_shell::KitlingDesktop::resource_editor,
    );
    let sheet = crate::test_harness::topmost_sheet(cx)
        .unwrap_or_else(|| panic!("the New resource sheet is open"));
    let choose = |label: &str, cx: &mut gpui::VisualTestContext| {
        click("create-resource-kind", cx);
        settle_library(cx);
        let items = cx
            .cx
            .update_window(sheet, |_, window, cx| {
                window.draw(cx).clear(cx);
                let mut items = gpui_base::test_support::snapshots(window)
                    .into_iter()
                    .filter(|node| node.role() == Some(gpui::Role::MenuItem))
                    .collect::<Vec<_>>();
                items.sort_by(|a, b| {
                    f32::from(a.bounds().origin.y).total_cmp(&f32::from(b.bounds().origin.y))
                });
                items
                    .iter()
                    .filter_map(|node| node.label().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|error| panic!("read the kind menu: {error}"));
        assert_eq!(
            items,
            [
                "Skill",
                "Agent",
                "Command",
                "Instruction",
                "Prompt",
                "Context"
            ]
        );
        let position = items
            .iter()
            .position(|item| item == label)
            .unwrap_or_else(|| panic!("{label} is listed"));
        for key in std::iter::repeat_n("down", position + 1).chain(["enter"]) {
            cx.cx.dispatch_keystroke(
                sheet,
                gpui::Keystroke::parse(key).unwrap_or_else(|error| panic!("{error}")),
            );
        }
        settle_library(cx);
    };

    choose("Instruction", cx);
    editor.read_with(cx, |editor, cx| {
        assert!(editor.intent(cx).is_some(), "the sheet stays open");
        assert_eq!(editor.state.read(cx).kind(), ResourceKind::Instruction);
    });

    choose("Context", cx);
    assert!(!cx.has_pending_prompt(), "choosing a kind types nothing");
    assert!(editor.read_with(cx, |editor, cx| editor.intent(cx).is_none()));
    assert_eq!(
        view.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        desktop_app::navigation::Route::Contexts
    );
}
