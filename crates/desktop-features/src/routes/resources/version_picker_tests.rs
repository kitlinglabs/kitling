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
use gpui_component::text::TextViewState;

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

/// Clicks the menu item whose name starts with `prefix`.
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

/// The picker's listed versions, newest first.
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

/// The previewed version's content as the details render it.
fn previewed_text(view: &gpui::Entity<KitlingDesktop>, cx: &mut VisualTestContext) -> String {
    let content = view.read_with(cx, |view, cx| {
        let route = view.resource_route.read(cx);
        match route
            .version_picker()
            .read(cx)
            .preview()
            .map(|p| p.content.clone())
        {
            Some(PreviewContent::Loaded(content)) => content,
            _ => panic!("the previewed version's content is read"),
        }
    });
    cx.update(|_, cx| {
        content.update(cx, TextViewState::select_all);
        content.read(cx).selected_text()
    })
}

fn previewing(view: &gpui::Entity<KitlingDesktop>, cx: &VisualTestContext) -> bool {
    view.read_with(cx, |view, cx| {
        view.resource_route
            .read(cx)
            .version_picker()
            .read(cx)
            .preview()
            .is_some()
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
            Some(format!("Version 3 · {}, choose a version", versions[0].time).as_str()),
        );
        let items = menu_items(cx);
        let labels: Vec<&str> = items.iter().filter_map(ElementSnapshot::label).collect();
        assert_eq!(
            labels,
            [
                format!(
                    "Version 3 · Edited in Kitling, {}, current version",
                    versions[0].time
                )
                .as_str(),
                format!("Version 2 · Edited in Kitling, {}", versions[1].time).as_str(),
                format!("Version 1 · {}, {}", versions[2].label, versions[2].time).as_str(),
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
        let (_library, _resource_id, view, cx) = open_skill(1, cx)?;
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
        assert!(!previewing(&view, cx));
        Ok(())
    })());
}

#[gpui::test]
fn choosing_an_earlier_version_previews_it_without_changing_anything(
    cx: &mut gpui::TestAppContext,
) {
    check((|| -> TestResult {
        let (library, resource_id, view, cx) = open_skill(3, cx)?;
        let before = library.revision_digests(&resource_id)?;
        open_menu(cx);
        let versions = listed(&view, cx);
        choose("Version 1 · ", cx);

        assert_eq!(
            label_of("resource-version-preview-bar", cx),
            Some(format!(
                "Viewing version 1 · {}. Agents still get version 3 until you restore.",
                versions[2].time
            ))
        );
        assert_eq!(
            label_of("resource-versions-fact", cx),
            Some(format!(
                "Version 1 · {}, choose a version",
                versions[2].time
            )),
            "the picker names the version shown"
        );
        assert!(rendered("resource-version-preview", cx));
        assert_eq!(
            previewed_text(&view, cx),
            "The words of version 1.\n",
            "the body is version 1's"
        );
        assert_eq!(
            label_of("resource-description-summary", cx).as_deref(),
            Some("Reviews changes."),
            "and so is its description"
        );
        assert!(!rendered("resource-edit-toggle", cx), "Edit is unavailable");
        assert_eq!(
            library.revision_digests(&resource_id)?,
            before,
            "choosing a version changes nothing"
        );
        Ok(())
    })());
}

#[gpui::test]
fn restore_from_the_preview_restores_that_version_over_the_one_in_use(
    cx: &mut gpui::TestAppContext,
) {
    check((|| -> TestResult {
        let (library, resource_id, view, cx) = open_skill(3, cx)?;
        let before = library.revision_digests(&resource_id)?;
        open_menu(cx);
        choose("Version 1 · ", cx);
        assert!(previewing(&view, cx));

        click("resource-version-preview-restore", cx);
        settle_library(cx);
        let after = library.revision_digests(&resource_id)?;
        assert_eq!(after.len(), 4, "one new version");
        assert_eq!(after[0], before[2], "with version 1's content");
        assert_eq!(after[1..], before[..], "over the version in use");
        assert!(!previewing(&view, cx), "the preview ends");
        assert!(!rendered("resource-version-preview-bar", cx));
        assert_eq!(label_of("restore-undo", cx).as_deref(), Some("Undo"));
        assert!(
            label_of("resource-versions-fact", cx)
                .is_some_and(|label| label.starts_with("Version 4 · ")),
            "the restored version is in use"
        );
        Ok(())
    })());
}

#[gpui::test]
fn back_to_current_escape_and_another_selection_end_the_preview(cx: &mut gpui::TestAppContext) {
    check((|| -> TestResult {
        let (library, resource_id, view, cx) = open_skill(2, cx)?;
        let other = library.create_skill("Deploy", "# Deploy")?;

        open_menu(cx);
        choose("Version 1 · ", cx);
        assert!(previewing(&view, cx));
        click("resource-version-preview-back", cx);
        settle_library(cx);
        assert!(!previewing(&view, cx), "Back to current ends it");
        assert!(rendered("resource-edit-toggle", cx), "Edit is back");

        open_menu(cx);
        choose("Version 1 · ", cx);
        assert!(previewing(&view, cx));
        cx.simulate_keystrokes("escape");
        settle_library(cx);
        assert!(!previewing(&view, cx), "Escape ends it");
        assert!(
            rendered("resource-more-actions", cx),
            "and the details stay open"
        );

        open_menu(cx);
        choose("Version 1 · ", cx);
        assert!(previewing(&view, cx));
        select(&view, &other, cx);
        assert!(!previewing(&view, cx), "another selection ends it");
        select(&view, &resource_id, cx);
        assert!(!rendered("resource-version-preview-bar", cx));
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
        assert_eq!(
            label_of("resource-version-preview-bar", cx),
            Some(format!(
                "Viewing the {} version. Agents still get the current version until you \
                 restore.",
                versions[1].time
            ))
        );
        Ok(())
    })());
}

#[test]
fn unnumbered_previews_name_the_date_and_the_current_version() {
    let version = PickerVersion {
        revision_id: desktop_app::test_id("sha256:old".to_owned()),
        number: None,
        label: "Edited in Kitling".into(),
        time: "Dec 12, 09:41".into(),
        is_current: false,
        description: String::new(),
    };
    assert_eq!(preview_title(&version), "Viewing the Dec 12, 09:41 version");
    assert_eq!(
        preview_body(None),
        "Agents still get the current version until you restore."
    );
    assert_eq!(version.short_label(), "Dec 12, 09:41");
    let numbered = PickerVersion {
        number: Some(3),
        ..version
    };
    assert_eq!(
        preview_title(&numbered),
        "Viewing version 3 · Dec 12, 09:41"
    );
    assert_eq!(
        preview_body(Some(4)),
        "Agents still get version 4 until you restore."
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
