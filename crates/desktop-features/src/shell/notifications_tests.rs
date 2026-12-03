//! A notification macOS delivers is only posted; one it won't deliver shows as a toast in the
//! open window, whose click and action button route like Notification Center's.

use gpui_component::WindowExt as _;
use std::cell::RefCell;
use std::rc::Rc;

use domain::identifiers::UpstreamSourceId;
use engine::read_models::LibraryStatusReadModel;
use gpui::{
    AppContext as _, Context, IntoElement, Render, SharedString, Styled as _, SystemNotification,
    SystemNotificationAction, TestAppContext, VisualTestContext, Window, div,
};
use runtime::outcomes::LibraryStatusUpdate;

use crate::actions::ShowUpdatedSource;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::shell::menu_bar::status_notification;
use crate::shell::source_notifications::SHOW_UPDATE_ACTION;
use crate::test_harness::{TempLibrary, open_library, settle_library};
use desktop_app::navigation::Route;

/// A window's content; its `Root` draws the toasts over it.
struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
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
    cx.update(|window, cx| window.notifications(cx).len())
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
