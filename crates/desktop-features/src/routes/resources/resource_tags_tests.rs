use super::*;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{TempLibrary, open_library, settle_library};
use domain::identifiers::ResourceId;
use domain::resource::ResourceKind;

/// The node whose element path ends with `suffix`, as drawn now, if it is drawn.
fn drawn(
    suffix: &[gpui::ElementId],
    cx: &mut gpui::VisualTestContext,
) -> Option<gpui_base::test_support::ElementSnapshot> {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.path().ends_with(suffix))
    })
}

/// Clicks the centre of the node whose element path ends with `suffix`.
fn click(suffix: &[gpui::ElementId], cx: &mut gpui::VisualTestContext) {
    let node = drawn(suffix, cx).unwrap_or_else(|| panic!("{suffix:?} is not drawn"));
    cx.simulate_click(node.bounds().center(), gpui::Modifiers::default());
    settle_library(cx);
}

/// The sidebar's first tag item.
fn first_sidebar_tag() -> [gpui::ElementId; 2] {
    [("primary-nav-tag", 0usize).into(), "item".into()]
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

/// The sidebar lists a tag once a Resource carries it; when its last member loses it, the tag
/// leaves the sidebar and its page goes back to All resources.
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

    let item = drawn(&first_sidebar_tag(), cx)
        .unwrap_or_else(|| panic!("the sidebar draws no tag while a Resource carries one"));
    assert_eq!(item.label(), Some("review, 1 resource"));
    click(&first_sidebar_tag(), cx);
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
        drawn(&first_sidebar_tag(), cx).is_none(),
        "the tag outlived its last member in the sidebar"
    );
    assert_eq!(
        tag_page(&view, cx),
        None,
        "the empty tag's page stayed open"
    );
}

/// A tag page's Turn off acts on the tag's Skills, Agents and Commands only: its Instruction
/// stays on, and so does a Resource without the tag.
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
    click(&first_sidebar_tag(), cx);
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

/// A tag in the details opens the tag's page.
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
