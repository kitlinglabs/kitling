use super::*;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{TempLibrary, open_library, redraw, settle_library};
use domain::identifiers::ResourceId;
use domain::resource::ResourceKind;

fn drawn(
    suffix: &[gpui::ElementId],
    cx: &mut gpui::VisualTestContext,
) -> Option<gpui_base::test_support::ElementSnapshot> {
    redraw(cx);
    cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.path().ends_with(suffix))
    })
}

fn click(suffix: &[gpui::ElementId], cx: &mut gpui::VisualTestContext) {
    let node = drawn(suffix, cx).unwrap_or_else(|| panic!("{suffix:?} is not drawn"));
    cx.simulate_click(node.bounds().center(), gpui::Modifiers::default());
    settle_library(cx);
}

/// The Library's tag names, as the Filter menu lists them.
fn listed_tags(view: &gpui::Entity<KitlingDesktop>, cx: &gpui::VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, cx| {
        view.library_route
            .read(cx)
            .shown_tags()
            .iter()
            .map(|tag| tag.name.clone())
            .collect()
    })
}

fn open_tag_page(
    view: &gpui::Entity<KitlingDesktop>,
    name: &str,
    cx: &mut gpui::VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.show_tag(name.to_owned(), window, cx);
    });
    settle_library(cx);
}

fn tag_page(view: &gpui::Entity<KitlingDesktop>, cx: &gpui::VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, cx| {
        view.library_route.read(cx).tag_page().map(str::to_owned)
    })
}

fn is_off(library: &TempLibrary, resource_id: &ResourceId) -> bool {
    storage::library_store::LibraryStore::open(library.path())
        .and_then(|store| store.is_off(resource_id.as_str()))
        .unwrap_or_else(|error| panic!("{error}"))
}

#[gpui::test]
fn a_tag_leaves_the_sidebar_with_its_last_member(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let tagged = library
        .create_tagged("Review", ResourceKind::Skill, &["review"])
        .unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("Plain", "# Plain")
        .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);

    assert_eq!(listed_tags(&view, cx), ["review"]);
    open_tag_page(&view, "review", cx);
    assert_eq!(tag_page(&view, cx).as_deref(), Some("review"));

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.submit_tag_change(
                TagChange::Remove {
                    tag: "review".to_owned(),
                    resource_ids: vec![tagged.clone()],
                },
                window,
                cx,
            );
        });
    });
    settle_library(cx);
    assert!(
        listed_tags(&view, cx).is_empty(),
        "the tag outlived its last member"
    );
    assert_eq!(
        tag_page(&view, cx),
        None,
        "the empty tag's page stayed open"
    );
}

#[gpui::test]
fn a_tag_page_turns_off_only_its_tagged_skills_agents_and_commands(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let create = |name: &str, kind: ResourceKind, tags: &[&str]| {
        library
            .create_tagged(name, kind, tags)
            .unwrap_or_else(|error| panic!("{error}"))
    };
    let skill = create("Review", ResourceKind::Skill, &["review"]);
    let agent = create("Reviewer", ResourceKind::Agent, &["review"]);
    let instruction = create("Conventions", ResourceKind::Instruction, &["review"]);
    let untagged = create("Plain", ResourceKind::Skill, &[]);
    let (view, cx) = open_library(cx, &library);
    open_tag_page(&view, "review", cx);
    assert_eq!(tag_page(&view, cx).as_deref(), Some("review"));

    let turn_off = ["tag-page-turn-off".into()];
    let button = drawn(&turn_off, cx).unwrap_or_else(|| panic!("the tag page draws no Turn off"));
    assert_eq!(
        button.label(),
        Some("Turn off these 2"),
        "the Instruction counted"
    );
    click(&turn_off, cx);

    assert!(is_off(&library, &skill), "the tagged Skill stayed on");
    assert!(is_off(&library, &agent), "the tagged Agent stayed on");
    assert!(
        !is_off(&library, &instruction),
        "the Instruction was turned off"
    );
    assert!(
        !is_off(&library, &untagged),
        "an untagged Skill was turned off"
    );
}

#[gpui::test]
fn a_tag_in_the_details_opens_its_page(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let resource_id = library
        .create_tagged("Review", ResourceKind::Skill, &["review"])
        .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id.clone()), cx);
            route.set_inspector_visible(true, cx);
            route.request_detail(window, cx);
        });
    });
    settle_library(cx);
    assert_eq!(tag_page(&view, cx), None);

    let chip = [("resource-tag", 0usize).into()];
    assert_eq!(
        drawn(&chip, cx)
            .unwrap_or_else(|| panic!("the details draw no tag"))
            .label(),
        Some("Open tag review")
    );
    click(&chip, cx);
    assert_eq!(tag_page(&view, cx).as_deref(), Some("review"));
}

#[gpui::test]
fn inline_tag_editing_adds_and_removes_tags_from_detail_pane(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let resource_id = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id.clone()), cx);
            route.set_inspector_visible(true, cx);
            route.request_detail(window, cx);
        });
    });
    settle_library(cx);
    assert!(
        listed_tags(&view, cx).is_empty(),
        "no tags exist before inline tagging"
    );

    // With no tag, the way to the picker is the quiet "Add tag…", named Add tag.
    let trigger = ["resource-detail-tag-trigger".into()];
    let prompt = drawn(&trigger, cx).unwrap_or_else(|| panic!("the Tags row offers Add tag…"));
    assert_eq!(prompt.role(), Some(gpui::Role::Button));
    assert_eq!(prompt.label(), Some("Add tag"));
    // Open the inline tag picker directly from the detail pane.
    click(&trigger, cx);
    let add_btn = ["resource-detail-add-tag".into()];
    assert!(
        drawn(&add_btn, cx).is_some(),
        "tag popover did not open after clicking Add tag"
    );
    cx.simulate_input("team");
    click(&add_btn, cx);

    let chip = [("resource-tag", 0usize).into()];
    assert_eq!(
        drawn(&chip, cx)
            .unwrap_or_else(|| panic!("the detail pane shows the newly added tag chip"))
            .label(),
        Some("Open tag team")
    );
    assert_eq!(
        listed_tags(&view, cx),
        ["team"],
        "the Library lists the new tag immediately"
    );
    // After a tag, it is the borderless `+`, still named Add tag.
    let plus = drawn(&trigger, cx).unwrap_or_else(|| panic!("the Tags row keeps its `+`"));
    assert_eq!(plus.role(), Some(gpui::Role::Button));
    assert_eq!(plus.label(), Some("Add tag"));

    // Remove the tag by clicking its checkbox inside the still-open popover.
    let checkbox = [("resource-detail-tag", 0usize).into()];
    click(&checkbox, cx);

    assert!(
        drawn(&chip, cx).is_none(),
        "removing the tag clears its chip from the detail pane"
    );
    assert!(
        listed_tags(&view, cx).is_empty(),
        "removing the last resource's tag clears it from the Library"
    );
}

#[gpui::test]
fn detail_pane_displays_and_copies_invocation_and_reflects_plugin_name(
    cx: &mut gpui::TestAppContext,
) {
    use crate::routes::resources::resource_presenters::{
        COPY_COMMAND, resource_invocation_command,
    };
    use desktop_ui::primitives::copy::COPIED;

    assert_eq!(
        resource_invocation_command("kitling", ResourceKind::Skill, "code-review").as_deref(),
        Some("/kitling:code-review")
    );
    assert_eq!(
        resource_invocation_command("acme", ResourceKind::Command, "deploy").as_deref(),
        Some("/acme:deploy")
    );
    assert_eq!(
        resource_invocation_command("acme", ResourceKind::Agent, "reviewer").as_deref(),
        Some("acme:reviewer")
    );
    assert_eq!(
        resource_invocation_command("kitling", ResourceKind::Instruction, "claude"),
        None
    );

    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let skill_id = library
        .create_skill("Code Review", "# Code Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let instruction_id = library
        .create_tagged("Conventions", ResourceKind::Instruction, &[])
        .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);

    let open = |id: &ResourceId, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.resource_route.update(cx, |route, cx| {
                route.select(Some(id.clone()), cx);
                route.set_inspector_visible(true, cx);
                route.request_detail(window, cx);
            });
        });
        settle_library(cx);
    };

    open(&skill_id, cx);
    let fact = ["resource-invocation-fact".into()];
    assert_eq!(
        drawn(&fact, cx)
            .unwrap_or_else(|| panic!("skill detail shows its invocation command"))
            .label(),
        Some("/kitling:code-review")
    );
    let copy_btn = ["resource-copy-invocation".into()];
    assert_eq!(
        drawn(&copy_btn, cx)
            .unwrap_or_else(|| panic!("skill detail shows the copy button"))
            .label(),
        Some(COPY_COMMAND)
    );
    click(&copy_btn, cx);
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("/kitling:code-review"));
    assert_eq!(
        drawn(&copy_btn, cx)
            .unwrap_or_else(|| panic!("copy button stays drawn with copied feedback"))
            .label(),
        Some(COPIED)
    );

    // Configuring a custom plugin name updates the displayed invocation immediately.
    cx.update(|_, cx| {
        let handle = cx
            .global::<desktop_app::supervisor::ApplicationSupervisor>()
            .handle();
        handle.set_plugin_name(cx, Some("acme".to_owned()));
    });
    settle_library(cx);
    assert_eq!(
        drawn(&fact, cx)
            .unwrap_or_else(|| panic!("invocation reflects updated plugin name"))
            .label(),
        Some("/acme:code-review")
    );

    // Instructions have no invocation command, so the Command row is hidden.
    open(&instruction_id, cx);
    assert!(
        drawn(&fact, cx).is_none(),
        "instructions do not display an invocation command"
    );
}

#[gpui::test]
fn detail_more_actions_shows_in_finder_and_opens_in_the_persons_editor(
    cx: &mut gpui::TestAppContext,
) {
    use crate::routes::resources::resource_presenters::SHOW_IN_FINDER;
    use crate::test_harness::RecordedEditors;
    use desktop_app::editors::{Editor, OpenWith};

    let editors = cx.update(|cx| RecordedEditors::install(&[Editor::Cursor, Editor::Xcode], cx));
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let skill_id = library
        .create_skill("Code Review", "# Code Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.select(Some(skill_id.clone()), cx);
            route.set_inspector_visible(true, cx);
            route.request_detail(window, cx);
        });
    });
    settle_library(cx);

    click(&["resource-more-actions".into()], cx);
    redraw(cx);
    let labels = cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .filter_map(|node| node.label().map(str::to_owned))
            .collect::<Vec<_>>()
    });
    assert!(
        labels.iter().any(|label| label == SHOW_IN_FINDER),
        "More actions missing {SHOW_IN_FINDER}: {labels:?}"
    );
    assert!(
        labels.iter().any(|label| label == "Open in Cursor"),
        "More actions missing Open in Cursor: {labels:?}"
    );
    // The Versions row opens Version history, so More actions does not repeat it; Delete
    // names what it deletes.
    assert!(
        !labels.iter().any(|label| label == "Version history"),
        "More actions repeats Version history: {labels:?}"
    );
    assert!(
        labels.iter().any(|label| label == "Delete skill…"),
        "More actions missing Delete skill…: {labels:?}"
    );

    let item = cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.label() == Some("Open in Cursor"))
            .map_or_else(
                || panic!("no Open in Cursor"),
                |node| node.bounds().center(),
            )
    });
    cx.simulate_click(item, gpui::Modifiers::default());
    cx.run_until_parked();
    let opened = editors.opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].1, OpenWith::Editor(Editor::Cursor));
    assert!(
        opened[0].0.ends_with("SKILL.md"),
        "opened {}",
        opened[0].0.display()
    );
}
