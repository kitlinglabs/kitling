//! A notification macOS delivers is only posted; one it won't deliver shows as a toast in the
//! open window, whose click and action button route like Notification Center's.

use std::cell::RefCell;
use std::rc::Rc;

use domain::identifiers::UpstreamSourceId;
use engine::read_models::LibraryStatusReadModel;
use gpui::{
    AppContext as _, Context, IntoElement, Render, Styled as _, SystemNotification,
    SystemNotificationAction, TestAppContext, VisualTestContext, Window, div,
};
use runtime::outcomes::LibraryStatusUpdate;

use crate::actions::ShowUpdatedSource;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::shell::menu_bar::status_notification;
use crate::shell::source_notifications::SHOW_UPDATE_ACTION;
use crate::test_harness::{
    TempLibrary, label_of, notice_count, open_library, redraw, settle_library,
};
use desktop_app::navigation::Route;

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

fn window(cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.update(crate::verify::mount::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|_| Blank);
        gpui_component::Root::new(view, window, cx)
    });
    cx.update(|_, cx| super::install(cx));
    cx
}

fn dispatched<A: gpui::Action + Clone>(cx: &mut VisualTestContext) -> Rc<RefCell<Vec<A>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&seen);
    cx.update(|_, cx| {
        cx.on_action(move |action: &A, _| sink.borrow_mut().push(action.clone()));
    });
    seen
}

/// Clicks `id` on a freshly drawn frame. Toasts don't slide in during tests: `init` turns on
/// reduced motion.
fn click(id: impl Into<gpui::ElementId>, cx: &mut VisualTestContext) {
    crate::test_harness::click(id, cx);
    cx.run_until_parked();
    // A closing toast leaves the list once its exit has drawn.
    redraw(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    redraw(cx);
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
    assert_eq!(notice_count(cx), 0);
}

#[gpui::test]
fn an_undeliverable_update_shows_a_toast_whose_show_opens_its_skill(cx: &mut TestAppContext) {
    let source = UpstreamSourceId::try_new("source-1").unwrap_or_else(|error| panic!("{error}"));
    let cx = window(cx);
    let shown = dispatched::<ShowUpdatedSource>(cx);
    cx.update(|_, cx| super::show(update_notification(&source), cx));
    cx.run_until_parked();
    assert!(cx.shown_system_notifications().is_empty());
    assert_eq!(notice_count(cx), 1);
    assert_eq!(
        label_of(SHOW_UPDATE_ACTION, cx).as_deref(),
        Some("Show: backend has an update")
    );

    click(SHOW_UPDATE_ACTION, cx);
    assert_eq!(*shown.borrow(), [ShowUpdatedSource(source)]);
    assert_eq!(notice_count(cx), 0, "Show closes the toast");
}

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

#[gpui::test]
fn an_undeliverable_status_notification_shows_a_toast_whose_open_shows_resources(
    cx: &mut TestAppContext,
) {
    let (_library, view, cx) = shell_on_settings(cx);
    let notification = attention_notification();
    let open = notification.actions[0].id.to_string();
    cx.update(|_, cx| super::show(notification, cx));
    settle_library(cx);
    assert_eq!(notice_count(cx), 1);
    redraw(cx);
    let alerts = cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .iter()
            .filter(|node| node.role() == Some(gpui::Role::Alert))
            .count()
    });
    assert!(alerts >= 1, "the toast is an alert");

    click(open, cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Skills);
    assert_eq!(notice_count(cx), 0, "Open closes the toast");
}

fn interrupted_change(index: usize) -> engine::recovery::RecoveryOperationSummary {
    engine::recovery::RecoveryOperationSummary {
        operation_id: format!("operation-{index}"),
        kind: "remove-project".into(),
        error: None,
        updated_at: "2026-12-27T08:00:00Z".into(),
    }
}

#[gpui::test]
fn an_interrupted_change_notification_opens_where_it_is_reviewed(cx: &mut TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    cx.update(|_, cx| super::install(cx));
    settle_library(cx);
    let status = |interrupted: usize| {
        let mut status = LibraryStatusReadModel::empty(engine::ids::LibraryId::from_u128(1));
        status.attention_count = interrupted;
        status.recovery_operations = (0..interrupted).map(interrupted_change).collect();
        LibraryStatusUpdate::Updated(std::sync::Arc::new(status))
    };
    let mut snapshot = None;
    assert_eq!(status_notification(&mut snapshot, &status(0)), None);
    let notification = status_notification(&mut snapshot, &status(1))
        .unwrap_or_else(|| panic!("an interrupted change raises a notification"));
    let open = notification.actions[0].id.to_string();
    cx.update(|_, cx| super::show(notification, cx));
    settle_library(cx);

    click(open, cx);

    let shown = view.read_with(cx, KitlingDesktop::navigation_location);
    assert_eq!(shown.route, Route::Settings);
    assert_eq!(
        shown.settings_page,
        crate::shell::navigation::SettingsPage::General
    );
}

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
    assert_eq!(notice_count(cx), 0, "nothing points away from Setup");

    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Skills, window, cx);
    });
    settle_library(cx);
    assert_eq!(
        notice_count(cx),
        1,
        "the held notification shows once Setup ends"
    );
}

fn open_sheet(
    window: &mut Window,
    cx: &mut gpui::App,
) -> crate::shell::native_sheet::NativeSheetHandle {
    crate::shell::native_sheet::open_native_sheet(
        window,
        cx,
        crate::shell::native_sheet::NativeSheetSpec::new(
            "Sheet",
            gpui::size(gpui::px(320.), gpui::px(200.)),
            |_, _| div().into_any_element(),
        ),
    )
    .unwrap_or_else(|error| panic!("open sheet: {error}"))
}

/// macOS makes an open sheet the key window; the toast belongs to the window under it, which
/// outlives the sheet.
#[gpui::test]
fn an_undeliverable_notification_under_a_key_sheet_shows_in_the_window(cx: &mut TestAppContext) {
    let source = UpstreamSourceId::try_new("source-1").unwrap_or_else(|error| panic!("{error}"));
    let cx = window(cx);
    let sheet = cx.update(open_sheet);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| cx.active_window()),
        Some(sheet.window_handle())
    );
    cx.update(|_, cx| super::show(update_notification(&source), cx));
    cx.run_until_parked();
    assert_eq!(notice_count(cx), 1);
}

fn registered_shell(
    route: Route,
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    gpui::Entity<KitlingDesktop>,
) {
    let slot = Rc::new(RefCell::new(None));
    let shell = Rc::clone(&slot);
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| crate::test_harness::desktop(window, cx));
        view.update(cx, |view, cx| view.set_route(route, window, cx));
        crate::shell::editor_lifecycle::register_window(&view, window, cx);
        *shell.borrow_mut() = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let view = slot
        .borrow_mut()
        .take()
        .unwrap_or_else(|| panic!("the window builds its shell"));
    (window, view)
}

/// The front window is the one under the key sheet, not the first one opened.
#[gpui::test]
fn a_status_notification_waits_while_setup_shows_under_a_key_sheet(cx: &mut TestAppContext) {
    cx.update(crate::verify::mount::init);
    let (_, resources) = registered_shell(Route::Skills, cx);
    let (setup_window, setup) = registered_shell(Route::Setup, cx);
    let sheet = setup_window
        .update(cx, |_, window, cx| open_sheet(window, cx))
        .unwrap_or_else(|error| panic!("update the Setup window: {error}"));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| cx.active_window()),
        Some(sheet.window_handle())
    );

    cx.update(|cx| {
        crate::shell::editor_lifecycle::announce_unless_setup(attention_notification(), cx);
    });
    cx.run_until_parked();
    assert_eq!(setup.read_with(cx, |shell, _| shell.held_notices.len()), 1);
    assert!(resources.read_with(cx, |shell, _| shell.held_notices.is_empty()));
}

#[test]
fn a_notice_goes_once_another_takes_its_place_or_it_no_longer_holds() {
    use crate::shell::menu_bar::ShownNotices;
    let status = |item: Option<&str>, interrupted: usize| {
        let mut status = LibraryStatusReadModel::empty(engine::ids::LibraryId::from_u128(1));
        status.attention_count = interrupted;
        status.recovery_operations = (0..interrupted).map(interrupted_change).collect();
        if let Some(item) = item {
            status.attention_count += 1;
            status.attention_resource_count = 1;
            status.attention_names = vec![item.to_owned()];
            status.attention_resource =
                domain::identifiers::ResourceId::try_new(item.to_owned()).ok();
        }
        LibraryStatusUpdate::Updated(std::sync::Arc::new(status))
    };
    let mut snapshot = None;
    let mut shown = ShownNotices::default();
    let mut step = |item, interrupted| {
        let update = status(item, interrupted);
        let posted = status_notification(&mut snapshot, &update);
        let gone = shown.outdated(posted.as_ref(), &update);
        (
            posted.map(|posted| posted.tag.to_string()),
            gone.iter().map(ToString::to_string).collect::<Vec<_>>(),
        )
    };
    let tag = |item: &str| format!("kitling-attention-item-{item}");
    let nothing = Vec::<String>::new;
    let interrupted = || "kitling-interrupted".to_owned();
    assert_eq!(step(None, 0), (None, nothing()));
    assert_eq!(step(Some("first"), 0), (Some(tag("first")), nothing()));
    assert_eq!(step(Some("first"), 0), (None, nothing()), "it still holds");
    assert_eq!(step(None, 0), (None, vec![tag("first")]), "fixed");
    assert_eq!(step(Some("second"), 0), (Some(tag("second")), nothing()));
    assert_eq!(
        step(Some("third"), 0),
        (None, vec![tag("second")]),
        "one was fixed as another broke"
    );
    assert_eq!(step(None, 0), (None, nothing()));
    assert_eq!(step(None, 1), (Some(interrupted()), nothing()));
    let (posted, gone) = step(Some("fourth"), 1);
    assert_eq!(
        (posted, gone),
        (Some(tag("fourth")), nothing()),
        "both hold"
    );
    assert_eq!(step(None, 1), (None, vec![tag("fourth")]));
    assert_eq!(step(None, 0), (None, vec![interrupted()]));
}

#[gpui::test]
fn dismissing_a_notice_takes_its_toast_away(cx: &mut TestAppContext) {
    let cx = window(cx);
    let notification = attention_notification();
    cx.update(|_, cx| super::show(notification.clone(), cx));
    cx.run_until_parked();
    assert_eq!(notice_count(cx), 1);
    cx.update(|window, cx| {
        let tag = notification.tag.clone();
        window.defer(cx, move |_, cx| {
            cx.defer(move |cx| super::dismiss(&tag, cx));
        });
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(notice_count(cx), 0);
    assert_eq!(cx.dismissed_system_notifications(), [notification.tag]);
}
