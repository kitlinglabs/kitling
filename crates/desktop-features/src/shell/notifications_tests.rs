//! A notification macOS delivers is only posted; one it won't deliver shows as a toast in the
//! open window, whose click and action button route like Notification Center's.

use std::cell::RefCell;
use std::rc::Rc;

use domain::identifiers::UpstreamSourceId;
use engine::read_models::LibraryStatusReadModel;
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    SystemNotification, SystemNotificationAction, TestAppContext, VisualTestContext, Window, div,
};
use runtime::outcomes::LibraryStatusUpdate;

use crate::actions::ShowUpdatedSource;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::shell::menu_bar::status_notification;
use crate::shell::source_notifications::SHOW_UPDATE_ACTION;
use crate::test_harness::{TempLibrary, open_library, settle_library};
use desktop_app::navigation::Route;

/// A window's content that draws the toasts, as the app's frame does.
struct Blank;

impl Render for Blank {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .children(gpui_component::Root::render_notification_layer(window, cx))
    }
}

/// A window under a `Root`, so toasts draw, with the undeliverable handler installed.
fn window(cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.update(crate::verify::mount::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|_| Blank);
        gpui_component::Root::new(view, window, cx)
    });
    cx.update(|_, cx| super::install(cx));
    cx
}

/// Every `A` dispatched from now on.
fn dispatched<A: gpui::Action + Clone>(cx: &mut VisualTestContext) -> Rc<RefCell<Vec<A>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&seen);
    cx.update(|_, cx| {
        cx.on_action(move |action: &A, _| sink.borrow_mut().push(action.clone()));
    });
    seen
}

fn toast_count(cx: &mut VisualTestContext) -> usize {
    cx.update(|window, cx| {
        gpui_component::Root::read(window, cx)
            .notification
            .read(cx)
            .notifications()
            .len()
    })
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

/// Clicks `id` on a freshly drawn frame. Toasts don't slide in during tests: `init` turns on
/// reduced motion.
fn click(cx: &mut VisualTestContext, id: &str) {
    draw(cx);
    let bounds = cx.update(|window, _| {
        desktop_ui::rendered_node(window, SharedString::from(id.to_owned())).bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    // A closing toast leaves the list once its exit has drawn.
    draw(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    draw(cx);
}

fn label_of(cx: &mut VisualTestContext, id: &str) -> Option<String> {
    draw(cx);
    cx.update(|window, _| {
        desktop_ui::rendered_node(window, SharedString::from(id.to_owned()))
            .label()
            .map(str::to_owned)
    })
}

fn update_notification(source: &UpstreamSourceId) -> SystemNotification {
    SystemNotification {
        tag: format!("kitling-update-{source}").into(),
        title: "backend has an update".into(),
        body: "From acme/skills".into(),
        actions: vec![SystemNotificationAction {
            id: SHOW_UPDATE_ACTION.into(),
            label: "Show".into(),
        }],
    }
}

#[gpui::test]
fn a_deliverable_notification_is_only_posted(cx: &mut TestAppContext) {
    let source = UpstreamSourceId::try_new("source-1").unwrap_or_else(|error| panic!("{error}"));
    let cx = window(cx);
    cx.update(|_, cx| {
        cx.set_app_identity("app.kitling.test", "Kitling");
        super::show(update_notification(&source), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.shown_system_notifications(),
        [update_notification(&source)]
    );
    assert_eq!(toast_count(cx), 0);
}

/// No app identity is the test platform's undeliverable case (a build outside an app bundle).
#[gpui::test]
fn an_undeliverable_update_shows_a_toast_whose_show_opens_its_skill(cx: &mut TestAppContext) {
    let source = UpstreamSourceId::try_new("source-1").unwrap_or_else(|error| panic!("{error}"));
    let cx = window(cx);
    let shown = dispatched::<ShowUpdatedSource>(cx);
    cx.update(|_, cx| super::show(update_notification(&source), cx));
    cx.run_until_parked();
    assert!(cx.shown_system_notifications().is_empty());
    assert_eq!(toast_count(cx), 1);
    assert_eq!(
        label_of(cx, SHOW_UPDATE_ACTION).as_deref(),
        Some("Show: backend has an update")
    );

    click(cx, SHOW_UPDATE_ACTION);
    assert_eq!(*shown.borrow(), [ShowUpdatedSource(source)]);
    assert_eq!(toast_count(cx), 0, "Show closes the toast");
}

/// The attention notification a Library raises when 1 item comes to need a fix after launch.
fn attention_notification() -> SystemNotification {
    let status = |attention_count| {
        let mut status = LibraryStatusReadModel::empty(engine::ids::LibraryId::from_u128(1));
        status.attention_count = attention_count;
        LibraryStatusUpdate::Updated(std::sync::Arc::new(status))
    };
    let mut snapshot = None;
    assert_eq!(status_notification(&mut snapshot, &status(0)), None);
    status_notification(&mut snapshot, &status(1))
        .unwrap_or_else(|| panic!("a rise into attention raises a notification"))
}

/// The real shell on Settings, with the undeliverable handler installed.
fn shell_on_settings(
    cx: &mut TestAppContext,
) -> (
    TempLibrary,
    gpui::Entity<KitlingDesktop>,
    &mut VisualTestContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = shell_on_settings_of(cx, &library);
    (library, view, cx)
}

/// [`shell_on_settings`] over `library`.
fn shell_on_settings_of<'a>(
    cx: &'a mut TestAppContext,
    library: &TempLibrary,
) -> (gpui::Entity<KitlingDesktop>, &'a mut VisualTestContext) {
    let (view, cx) = open_library(cx, library);
    cx.update(|_, cx| super::install(cx));
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Settings, window, cx);
    });
    settle_library(cx);
    (view, cx)
}

/// Gives `resource_id` a copy Kitling delivered to Claude Code that was changed there, so it
/// needs attention.
fn change_a_delivered_copy(
    library: &TempLibrary,
    resource_id: &domain::identifiers::ResourceId,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut store = storage::library_store::LibraryStore::open(library.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    let resource = snapshot
        .resources
        .iter()
        .find(|resource| &resource.id == resource_id)
        .ok_or("the Resource is in the Library")?
        .clone();
    let target = domain::installation::HarnessTarget {
        id: domain::identifiers::TargetId::try_new("claude-code:user:user")?,
        harness: domain::harness::HarnessId::ClaudeCode,
        scope: domain::resource::Scope::User,
        label: "Claude Code · User".into(),
        root_path: "/nonexistent/kitling-unit-test-home/.claude".into(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    };
    let path = format!("{}/skills/{}", target.root_path, resource.slug);
    snapshot
        .installation_receipts
        .push(domain::installation::InstallationReceipt {
            id: domain::identifiers::InstallationId::try_new("changed-copy")?,
            resource_id: resource.id.clone(),
            target_id: target.id.clone(),
            harness: target.harness,
            scope: target.scope,
            target_label: target.label.clone(),
            absolute_path: path.clone(),
            artifact_root: path,
            digest: resource.bundle_digest.to_string(),
            files: Vec::new(),
            installed_at: "2026-11-27T00:00:00Z".into(),
            status: domain::installation::InstallationStatus::Modified,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        });
    if !snapshot.targets.iter().any(|known| known.id == target.id) {
        snapshot.targets.push(target);
    }
    store.publish_authoritative_snapshot(&snapshot, "test-changed-copy")?;
    Ok(())
}

/// The toast's Open reaches the shell's own handler (no global listener stands in for it) and
/// shows Resources. The toast is announced as an alert.
#[gpui::test]
fn an_undeliverable_status_notification_shows_a_toast_whose_open_shows_resources(
    cx: &mut TestAppContext,
) {
    let (_library, view, cx) = shell_on_settings(cx);
    let notification = attention_notification();
    let open = notification.actions[0].id.to_string();
    cx.update(|_, cx| super::show(notification, cx));
    settle_library(cx);
    assert_eq!(toast_count(cx), 1);
    draw(cx);
    let alerts = cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .iter()
            .filter(|node| node.role() == Some(gpui::Role::Alert))
            .count()
    });
    assert!(alerts >= 1, "the toast is an alert");

    click(cx, &open);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Resources);
    assert_eq!(toast_count(cx), 0, "Open closes the toast");
}

/// Open on the attention toast lists exactly the Resources needing attention, with the filter's
/// chip showing, whatever filter was set before.
#[gpui::test]
fn open_on_the_attention_toast_lists_only_what_needs_attention(cx: &mut TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let pdf = library
        .create_skill("pdf", "# pdf")
        .unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("keep", "# keep")
        .unwrap_or_else(|error| panic!("{error}"));
    change_a_delivered_copy(&library, &pdf).unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = shell_on_settings_of(cx, &library);
    let library_route = view.read_with(cx, |view, _| view.library_route.clone());
    library_route.update(cx, |route, _| {
        route.set_kind_filter(crate::routes::library::library_projection::KindFilter::Agent);
    });
    let notification = attention_notification();
    let open = notification.actions[0].id.to_string();
    cx.update(|_, cx| super::show(notification, cx));
    settle_library(cx);

    click(cx, &open);
    settle_library(cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Resources);
    let (needs_attention, kind, names) = library_route.read_with(cx, |route, _| {
        let model = route.model();
        (
            model.needs_attention,
            model.kind_filter,
            model
                .library_resource_page
                .as_ref()
                .map(|page| {
                    page.entries
                        .iter()
                        .map(|entry| entry.name.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
        )
    });
    assert!(needs_attention);
    assert_eq!(
        kind,
        crate::routes::library::library_projection::KindFilter::All,
        "Open clears the filters that could hide an item"
    );
    assert_eq!(names, ["pdf"]);
    assert_eq!(
        label_of(cx, "remove-attention-filter").as_deref(),
        Some("Remove Needs attention filter"),
        "the filter shows as a chip that removes it"
    );
}

/// A status notification raised while Setup shows waits, as the window's other notices do,
/// and shows once Setup ends.
#[gpui::test]
fn a_status_notification_waits_while_setup_shows(cx: &mut TestAppContext) {
    let (_library, view, cx) = shell_on_settings(cx);
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Setup, window, cx);
    });
    settle_library(cx);
    cx.update(|_, cx| {
        crate::shell::editor_lifecycle::announce_unless_setup(attention_notification(), cx);
    });
    settle_library(cx);
    assert_eq!(toast_count(cx), 0, "nothing points away from Setup");

    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Resources, window, cx);
    });
    settle_library(cx);
    assert_eq!(
        toast_count(cx),
        1,
        "the held notification shows once Setup ends"
    );
}
