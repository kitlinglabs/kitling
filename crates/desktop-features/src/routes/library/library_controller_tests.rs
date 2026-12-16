//! Tests for the Library session controller.

use crate::routes::discover::sources::source_folder::{FolderPhase, SourceTarget};
use crate::routes::resources::publish::share_sheet::{ShareStep, SharedSkill};
use crate::test_harness::{TempLibrary, open_library, settle_library};
use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
use engine::insights::activity::ActivityWindow;
use engine::queries::ResourcePageRequest;
use engine::{
    insights::activity::{ActivityCoverageStatus, ResourceInsightSummary},
    read_models::ResourceListEntry,
};
use gpui::AppContext as _;

#[test]
fn activity_failure_degrades_existing_page_without_erasing_footprint() {
    let mut insights = ResourceInsightSummary::empty(ActivityWindow::Days7);
    insights.current_instruction_tokens = Some(128);
    let mut page = test_resource_page(
        &ResourcePageRequest::new(0, 10, "", None),
        vec![ResourceListEntry {
            name: "Resource".into(),
            file_count: 0,
            insights,
            ..test_list_entry("resource")
        }],
    );

    for entry in &mut page.entries {
        entry.insights.coverage.status = ActivityCoverageStatus::Unavailable;
    }

    assert_eq!(
        page.entries[0].insights.coverage.status,
        ActivityCoverageStatus::Unavailable
    );
    assert_eq!(
        page.entries[0].insights.current_instruction_tokens,
        Some(128)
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

/// A sheet that cannot open (here its window is still being built, so nothing can attach to it)
/// leaves the state behind it closed: nothing shows it, and nothing waits on it.
#[gpui::test]
fn a_sheet_that_cannot_open_leaves_its_state_closed(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let resource_id = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let controller = view.read_with(cx, |view, _| view.library.clone());
    let skill = SharedSkill {
        resource_id: resource_id.clone(),
        name: "Review".to_owned(),
        slug: "review".to_owned(),
    };
    let target = SourceTarget {
        resource_id,
        source_id: desktop_app::test_id("source"),
        folder: None,
        name: "review".into(),
    };
    cx.cx.add_window(|window, cx| {
        let publish = controller.read(cx).publish().clone();
        publish.update(cx, |publish, cx| publish.open_share(skill, window, cx));
        controller.update(cx, |library, cx| {
            library
                .discover()
                .clone()
                .update(cx, |flow, cx| flow.open_add_from_git(window, cx));
            library.discover().clone().update(cx, |flow, cx| {
                flow.open_change_source_folder(target, window, cx);
            });
        });
        gpui_component::Root::new(cx.new(|_| Blank), window, cx)
    });
    settle_library(cx);
    controller.read_with(cx, |library, cx| {
        assert!(!library.sheet_open(cx), "a sheet is recorded as open");
        assert_eq!(
            library.publish().read(cx).share_step(cx),
            Some(ShareStep::Closed),
            "Share"
        );
        assert_eq!(
            library
                .discover()
                .read(cx)
                .add_from_git
                .existing()
                .map(|sheet| sheet.read(cx).is_shown()),
            Some(false),
            "Add from git"
        );
        assert!(
            library.discover().read(cx).add_from_git_view.is_none(),
            "Add from git kept its fields"
        );
        assert_eq!(
            library
                .discover()
                .read(cx)
                .source_folder
                .existing()
                .map(|sheet| sheet.read(cx).phase()),
            Some(FolderPhase::Closed),
            "Change source folder"
        );
    });
}
