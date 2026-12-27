//! The Versions picker on a real temporary Library: the menu it opens, the preview of an earlier
//! version, and the Restore, Back to current and Escape that leave it.

use super::*;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{
    TempLibrary, TestResult, check, click, label_of, open_library, rendered, select, settle_library,
};
use chrono::TimeZone as _;
use domain::identifiers::ResourceId;
use gpui::VisualTestContext;
use gpui_base::test_support::ElementSnapshot;

type OpenSkill<'a> = (
    TempLibrary,
    ResourceId,
    gpui::Entity<KitlingDesktop>,
    &'a mut VisualTestContext,
);

/// "Review" with `versions` published versions, the first described "Reviews changes." and
/// each saying which it is, selected with the app's keys bound.
fn open_skill(
    versions: usize,
    cx: &mut gpui::TestAppContext,
) -> Result<OpenSkill<'_>, Box<dyn std::error::Error>> {
    let library = TempLibrary::new()?;
    let resource_id =
        library.create_described_skill("Review", "Reviews changes.", &body_of_version(1))?;
    for version in 2..=versions {
        let head = library.head(&resource_id)?;
        library.update_skill(&resource_id, "Review", &body_of_version(version), &head)?;
    }
    let (view, cx) = open_library(cx, &library);
    cx.update(|window, cx| {
        cx.bind_keys(crate::keymap::app_key_bindings());
        window.activate_window();
    });
    settle_library(cx);
    select(&view, &resource_id, cx);
    Ok((library, resource_id, view, cx))
}

fn body_of_version(version: usize) -> String {
    format!("# Review\n\nThe words of version {version}.\n")
}

fn open_menu(cx: &mut VisualTestContext) {
    click("resource-versions-fact", cx);
    settle_library(cx);
}

fn menu_items(cx: &mut VisualTestContext) -> Vec<ElementSnapshot> {
    crate::test_harness::redraw(cx);
    cx.update(|window, _| {
        let mut items: Vec<ElementSnapshot> = gpui_base::test_support::snapshots(window)
            .into_iter()
            .filter(|node| node.role() == Some(gpui::Role::MenuItem))
            .collect();
        items.sort_by(|a, b| {
            a.bounds()
                .origin
                .y
                .partial_cmp(&b.bounds().origin.y)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        items
    })
}

fn menu_labels(cx: &mut VisualTestContext) -> Vec<String> {
    menu_items(cx)
        .iter()
        .filter_map(|item| item.label().map(str::to_owned))
        .collect()
}

fn choose(prefix: &str, cx: &mut VisualTestContext) {
    choose_where(|label| label.starts_with(prefix), cx);
}

fn choose_where(matches: impl Fn(&str) -> bool, cx: &mut VisualTestContext) {
    let item = menu_items(cx)
        .into_iter()
        .find(|item| item.label().is_some_and(&matches))
        .unwrap_or_else(|| panic!("no such menu item"));
    cx.simulate_click(item.bounds().center(), gpui::Modifiers::none());
    settle_library(cx);
}

fn listed(view: &gpui::Entity<KitlingDesktop>, cx: &VisualTestContext) -> Rc<[PickerVersion]> {
    view.read_with(cx, |view, cx| {
        match view
            .resource_route
            .read(cx)
            .version_picker()
            .read(cx)
            .list()
        {
            PickerList::Loaded(versions) => Rc::clone(versions),
            other => panic!("the list is read: {other:?}"),
        }
    })
}

fn notified(text: &str, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .iter()
            .any(|node| node.label() == Some(text))
    })
}

fn saved_copy_source(harness: domain::harness::HarnessId) -> domain::resource::NativeSourceRef {
    let path = "/Users/ada/.cursor/skills/review";
    domain::resource::NativeSourceRef {
        id: format!("source-{harness:?}"),
        harness,
        scope: domain::resource::Scope::User,
        project_id: None,
        logical_path: path.into(),
        real_path: path.into(),
        format: domain::resource::RepresentationFormat::AgentSkill,
        adopted_digest: "bundle".into(),
        delivered_bundle_digest: None,
        status: domain::resource::SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    }
}

#[gpui::test]
fn the_picker_names_the_version_in_use_and_lists_published_versions_newest_first(
    cx: &mut gpui::TestAppContext,
) {
    check((|| -> TestResult {
        let library = TempLibrary::new()?;
        let resource_id =
            library.create_described_skill("Review", "Reviews changes.", &body_of_version(1))?;
        for version in 2..=3 {
            let head = library.head(&resource_id)?;
            library.update_skill(&resource_id, "Review", &body_of_version(version), &head)?;
        }
        // A harness copy saved before syncing stays in Version history, never in the picker.
        let head = library.head(&resource_id)?;
        let cursor = domain::harness::HarnessId::Cursor;
        let saved = storage::authoring::ResourceAuthoring::default().save_copy_revision(
            library.path(),
            &resource_id,
            &head,
            (&saved_copy_source(cursor), cursor),
            vec![storage::authoring::AdoptedResourceFile {
                relative_path: "SKILL.md".into(),
                content: b"# Review\n\nCursor's words.\n".to_vec(),
                executable: false,
                media_type: "text/markdown".into(),
            }],
        )?;
        assert!(matches!(
            saved,
            storage::authoring::SavedCopyOutcome::Saved(_)
        ));
        let (view, cx) = open_library(cx, &library);
        select(&view, &resource_id, cx);

        let trigger =
            cx.update(|window, _| desktop_ui::rendered_node(window, "resource-versions-fact"));
        assert_eq!(trigger.role(), Some(gpui::Role::Button));
        open_menu(cx);
        let versions = listed(&view, cx);
        assert_eq!(
            label_of("resource-versions-fact", cx).as_deref(),
            Some("Version 3, choose a version"),
        );
        let items = menu_items(cx);
        let labels: Vec<&str> = items.iter().filter_map(ElementSnapshot::label).collect();
        assert_eq!(
            labels,
            [
                format!(
                    "Version 3, Edited in Kitling on {}, current version",
                    versions[0].time
                )
                .as_str(),
                format!("Version 2, Edited in Kitling on {}", versions[1].time).as_str(),
                format!("Version 1, {} on {}", versions[2].label, versions[2].time).as_str(),
                SHOW_FULL_HISTORY,
            ]
        );
        let checked: Vec<Option<bool>> =
            items.iter().take(3).map(ElementSnapshot::checked).collect();
        assert_eq!(
            checked,
            [Some(true), None, None],
            "only the version in use is checked"
        );
        assert!(
            !labels.iter().any(|label| label.contains("before syncing")),
            "saved copies stay in Version history: {labels:?}"
        );

        choose(SHOW_FULL_HISTORY, cx);
        assert!(
            rendered("version-history", cx),
            "Show full history opens it"
        );
        Ok(())
    })());
}

#[gpui::test]
fn one_version_keeps_the_button_that_opens_version_history(cx: &mut gpui::TestAppContext) {
    check((|| -> TestResult {
        let (_library, _resource_id, _view, cx) = open_skill(1, cx)?;
        let fact =
            cx.update(|window, _| desktop_ui::rendered_node(window, "resource-versions-fact"));
        assert_eq!(fact.role(), Some(gpui::Role::Button));
        assert_eq!(fact.description(), Some("Version history"));
        assert!(
            fact.label()
                .is_some_and(|label| label.starts_with("1 version")),
            "{:?}",
            fact.label()
        );
        click("resource-versions-fact", cx);
        settle_library(cx);
        assert!(menu_labels(cx).is_empty(), "no menu opens");
        assert!(rendered("version-history", cx));
        assert!(!rendered("restore-undo", cx), "nothing switched");
        Ok(())
    })());
}

#[gpui::test]
fn choosing_an_earlier_version_switches_to_it_and_undo_switches_back(
    cx: &mut gpui::TestAppContext,
) {
    check((|| -> TestResult {
        let (library, resource_id, view, cx) = open_skill(3, cx)?;
        let before = library.revision_digests(&resource_id)?;
        open_menu(cx);
        let versions = listed(&view, cx);
        choose("Version 1, ", cx);
        settle_library(cx);

        let after = library.revision_digests(&resource_id)?;
        assert_eq!(after.len(), 4, "history moves forward");
        assert_eq!(after[0], before[2], "with version 1's content");
        assert_eq!(after[1..], before[..], "over the version in use");
        assert!(
            rendered("resource-edit-toggle", cx),
            "the details stay editable"
        );
        assert_eq!(label_of("restore-undo", cx).as_deref(), Some("Undo"));
        assert!(
            notified("Now using version 1 of Review", cx),
            "the notice names the version now in use"
        );
        assert_eq!(
            label_of("resource-versions-fact", cx).as_deref(),
            Some("Version 1, choose a version"),
            "version 1 is in use again, not a new version 4"
        );
        open_menu(cx);
        assert_eq!(
            menu_labels(cx),
            [
                format!("Version 3, Edited in Kitling on {}", versions[0].time),
                format!("Version 2, Edited in Kitling on {}", versions[1].time),
                format!(
                    "Version 1, {} on {}, current version",
                    versions[2].label, versions[2].time
                ),
                SHOW_FULL_HISTORY.to_owned(),
            ],
            "the restore is not a version of its own"
        );
        cx.simulate_keystrokes("escape");
        settle_library(cx);

        click("restore-undo", cx);
        settle_library(cx);
        assert_eq!(
            label_of("resource-versions-fact", cx).as_deref(),
            Some("Version 3, choose a version"),
            "Undo puts version 3 back in use"
        );
        Ok(())
    })());
}

#[gpui::test]
fn a_restore_refused_after_moving_on_is_said(cx: &mut gpui::TestAppContext) {
    check((|| -> TestResult {
        let (library, review, view, cx) = open_skill(2, cx)?;
        let deploy = library.create_skill("Deploy", "# Deploy")?;
        open_menu(cx);
        let first = listed(&view, cx)[1].revision_id.clone();
        cx.simulate_keystrokes("escape");
        // Saved elsewhere, so the version in use is no longer the one the picker names.
        let head = library.head(&review)?;
        library.update_skill(&review, "Review", &body_of_version(3), &head)?;

        let route = view.read_with(cx, |view, _| view.resource_route.clone());
        route.update_in(cx, |route, window, cx| {
            route.choose_version(&first, window, cx);
            route.select(Some(deploy), cx);
        });
        settle_library(cx);
        assert_eq!(crate::test_harness::notice_count(cx), 1);
        Ok(())
    })());
}

#[gpui::test]
fn an_edit_after_going_back_is_the_next_version(cx: &mut gpui::TestAppContext) {
    check((|| -> TestResult {
        let library = TempLibrary::new()?;
        let resource_id =
            library.create_described_skill("Review", "Reviews changes.", &body_of_version(1))?;
        for version in 2..=3 {
            let head = library.head(&resource_id)?;
            library.update_skill(&resource_id, "Review", &body_of_version(version), &head)?;
        }
        let first = storage::library_store::LibraryStore::open(library.path())?
            .resource_revisions(resource_id.as_str(), 100)?
            .last()
            .ok_or("no versions")?
            .revision_id()
            .clone();
        storage::authoring::ResourceAuthoring::default().restore_revision(
            library.path(),
            &resource_id,
            &first,
            &library.head(&resource_id)?,
        )?;
        let head = library.head(&resource_id)?;
        library.update_skill(&resource_id, "Review", &body_of_version(4), &head)?;
        let (view, cx) = open_library(cx, &library);
        select(&view, &resource_id, cx);

        open_menu(cx);
        assert_eq!(
            label_of("resource-versions-fact", cx).as_deref(),
            Some("Version 4, choose a version"),
        );
        let labels = menu_labels(cx);
        assert_eq!(
            labels
                .iter()
                .map(|label| label.split(", ").next().unwrap_or_default())
                .collect::<Vec<_>>(),
            [
                "Version 4",
                "Version 3",
                "Version 2",
                "Version 1",
                SHOW_FULL_HISTORY
            ],
            "numbers run on without a gap for the restore: {labels:?}"
        );
        Ok(())
    })());
}

#[gpui::test]
fn switching_a_skill_that_follows_its_source_offers_undo(cx: &mut gpui::TestAppContext) {
    check((|| -> TestResult {
        let (library, resource_id, view, cx) = open_skill(2, cx)?;
        let mut status = crate::routes::discover::sources::sources_state::tests::status(None);
        status.members[0].resource_id = resource_id.clone();
        status.members[0].updates = engine::upstream::FollowState::Following;
        status.source.members[0].resource_id = resource_id.clone();
        let sources = view.read_with(cx, |view, cx| view.library.read(cx).sources().clone());
        sources.update(cx, |sources, cx| sources.receive(Ok(vec![status]), cx));
        settle_library(cx);
        let before = library.revision_digests(&resource_id)?;

        open_menu(cx);
        choose("Version 1, ", cx);
        settle_library(cx);
        assert!(notified(
            "Now using version 1 of Review, updates paused",
            cx
        ));
        assert_eq!(
            label_of("restore-undo", cx).as_deref(),
            Some("Undo"),
            "a wrong choice is one click from undone"
        );
        assert!(!rendered("restore-resume-updates", cx));
        crate::test_harness::redraw(cx);
        click("restore-undo", cx);
        settle_library(cx);
        let after = library.revision_digests(&resource_id)?;
        assert_eq!(after.len(), before.len() + 2);
        assert_eq!(after[0], before[0], "Undo puts the version back");
        Ok(())
    })());
}

#[gpui::test]
fn choosing_the_version_in_use_changes_nothing(cx: &mut gpui::TestAppContext) {
    check((|| -> TestResult {
        let (library, resource_id, _view, cx) = open_skill(2, cx)?;
        let before = library.revision_digests(&resource_id)?;
        open_menu(cx);
        choose("Version 2, ", cx);
        settle_library(cx);
        assert_eq!(library.revision_digests(&resource_id)?, before);
        assert!(!rendered("restore-undo", cx), "nothing to undo");
        Ok(())
    })());
}

#[gpui::test]
fn a_history_longer_than_one_read_labels_versions_by_date(cx: &mut gpui::TestAppContext) {
    check((|| -> TestResult {
        let (_library, _resource_id, view, cx) = open_skill(VERSION_HISTORY_LIMIT, cx)?;
        open_menu(cx);
        let versions = listed(&view, cx);
        assert!(versions.iter().all(|version| version.number.is_none()));
        assert_eq!(
            label_of("resource-versions-fact", cx),
            Some(format!("{}, choose a version", versions[0].time))
        );
        let labels = menu_labels(cx);
        assert_eq!(
            labels.first().map(String::as_str),
            Some(format!("Edited in Kitling, {}, current version", versions[0].time).as_str())
        );
        assert!(
            !labels.iter().any(|label| label.starts_with("Version ")),
            "{labels:?}"
        );
        let earlier = format!("Edited in Kitling, {}", versions[1].time);
        choose_where(|label| label == earlier, cx);
        settle_library(cx);
        assert_eq!(
            label_of("resource-versions-fact", cx),
            Some(format!("{}, choose a version", versions[1].time)),
            "the version chosen is in use, named by its date"
        );
        assert!(notified("Restored Review", cx));
        Ok(())
    })());
}

#[test]
fn a_version_in_another_format_says_why_it_cannot_be_chosen() {
    let version = PickerVersion {
        revision_id: desktop_app::test_id("sha256:old".to_owned()),
        number: Some(2),
        label: "Edited in Kitling".into(),
        time: "Dec 12, 09:41".into(),
        is_current: false,
        usable: true,
    };
    assert_eq!(version.title(), "Version 2");
    assert_eq!(version.detail(), "Edited in Kitling on Dec 12, 09:41");
    assert_eq!(
        version.accessible_name(),
        "Version 2, Edited in Kitling on Dec 12, 09:41"
    );
    let other_format = PickerVersion {
        usable: false,
        ..version
    };
    assert_eq!(
        other_format.detail(),
        "Edited in Kitling on Dec 12, 09:41 (in another format)"
    );
    assert_eq!(
        other_format.accessible_name(),
        "Version 2, Edited in Kitling on Dec 12, 09:41 (in another format)"
    );
}

#[test]
fn a_version_is_named_by_its_day_and_time() {
    let now = Local
        .with_ymd_and_hms(2026, 12, 16, 9, 0, 0)
        .single()
        .unwrap_or_else(|| panic!("a local time"));
    let created = |year, month, day, hour, minute| {
        Local
            .with_ymd_and_hms(year, month, day, hour, minute, 0)
            .single()
            .unwrap_or_else(|| panic!("a local time"))
            .to_rfc3339()
    };
    assert_eq!(
        version_time_label(&created(2026, 12, 12, 14, 2), now),
        "Dec 12, 14:02"
    );
    assert_eq!(
        version_time_label(&created(2025, 3, 4, 9, 5), now),
        "Mar 4, 2025, 09:05"
    );
}
