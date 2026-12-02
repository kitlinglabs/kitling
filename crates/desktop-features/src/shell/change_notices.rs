//! The window's notifications for what happens without a click in it: changes agents and
//! automatic updates make (Undo, What changed) and requests that are not about a Resource
//! (Review). None shows over Setup: they wait there and show once Setup ends, so nothing points
//! away from it.

use super::desktop_shell::KitlingDesktop;
use super::navigation::SettingsPage;
use super::problem_toast::{UnexpectedQuitToast, show_unexpected_quit};
use crate::routes::library::library_changes::ChangeNotice;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::search::global_search_route::GlobalSearchTarget;
use desktop_app::help::CrashNotice;
use desktop_app::navigation::Route;
use desktop_app::supervisor::ApplicationSupervisor;
use domain::content_proposal::ContentProposal;
use gpui::{Context, IntoElement as _, ParentElement as _, Styled as _, Window, div};
use gpui_component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    notification::Notification,
};

/// A notification held while Setup shows.
pub(crate) enum HeldNotice {
    Change(ChangeNotice),
    Request(ContentProposal),
    /// A Library status notification (attention, or a failed refresh).
    Status(gpui::SystemNotification),
    /// The one-time review of copies an older Kitling made by mistake.
    NumberedCopies(Vec<engine::read_models::NumberedCopy>),
}

/// Keys a change's notification by the skill it is about, so a newer one replaces it.
struct ChangeNoticeId;

/// Keys a harness folder change's notification by its harness.
struct RootChangeNoticeId;

/// The buttons a change's notification offers.
const UNDO: &str = "Undo";
const WHAT_CHANGED: &str = "What changed";
const SHOW: &str = "Show";
/// The button on a harness folder change: Settings → Harnesses, where the folder is chosen.
pub(crate) const CHOOSE_FOLDER: &str = "Choose folder";

impl KitlingDesktop {
    /// Shows `notice`, or holds it while Setup shows.
    pub(crate) fn announce_change(
        &mut self,
        notice: ChangeNotice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.route(cx) == Route::Setup {
            self.held_notices.push(HeldNotice::Change(notice));
            return;
        }
        Self::show_change(&notice, window, cx);
    }

    /// Announces a request that is not about a Resource, or holds it while Setup shows.
    pub(crate) fn announce_request(
        &mut self,
        request: ContentProposal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.route(cx) == Route::Setup {
            self.held_notices.push(HeldNotice::Request(request));
            return;
        }
        self.library.update(cx, |_, cx| {
            LibrarySessionController::announce_request(&request, window, cx);
        });
    }

    /// Shows what was held while Setup showed, once it no longer does.
    pub(crate) fn release_held_notices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.route(cx) == Route::Setup || self.held_notices.is_empty() {
            return;
        }
        for held in std::mem::take(&mut self.held_notices) {
            match held {
                HeldNotice::Change(notice) => self.announce_change(notice, window, cx),
                HeldNotice::Request(request) => self.announce_request(request, window, cx),
                HeldNotice::Status(notification) => {
                    crate::shell::notifications::show(notification, cx);
                }
                HeldNotice::NumberedCopies(copies) => {
                    self.offer_numbered_copies(copies, window, cx);
                }
            }
        }
    }

    /// Tells this window once, outside Setup, that Kitling quit unexpectedly last time.
    pub(crate) fn announce_unexpected_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.unexpected_quit_announced || self.route(cx) == Route::Setup {
            return;
        }
        let Some(crash) = CrashNotice::pending(cx) else {
            return;
        };
        self.unexpected_quit_announced = true;
        show_unexpected_quit(crash, &self.library_route, window, cx);
    }

    /// Shows the unexpected-quit toast once the window is in its `Root`, and removes it when
    /// another window's is reported or dismissed.
    pub(super) fn observe_unexpected_quit(
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Subscription {
        cx.defer_in(window, |this, window, cx| {
            if window.root::<gpui_component::Root>().flatten().is_some() {
                this.announce_unexpected_quit(window, cx);
            }
        });
        cx.observe_global_in::<CrashNotice>(window, |_, window, cx| {
            if CrashNotice::pending(cx).is_none() {
                window.remove_notification::<UnexpectedQuitToast>(cx);
            }
        })
    }

    /// Tells each harness folder that changed since the last launch once, outside Setup, with
    /// Choose folder opening Settings → Harnesses, where its question waits.
    pub(crate) fn announce_root_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.route(cx) == Route::Setup {
            return;
        }
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return;
        };
        let changes = supervisor
            .harness_availability()
            .read(cx)
            .root_changes()
            .to_vec();
        for change in changes {
            if self.root_changes_announced.contains(&change) {
                continue;
            }
            let (title, message) = crate::presenters::root_change_notice(&change);
            let shell = cx.weak_entity();
            let label = format!("{CHOOSE_FOLDER}: {title}");
            let notification = Notification::warning(message)
                .title(title)
                .action(move |_, _, _| {
                    let shell = shell.clone();
                    Button::new("root-change-choose-folder")
                        .label(CHOOSE_FOLDER)
                        .accessibility_label(label.clone())
                        .on_click(move |_, window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.open_settings_page(SettingsPage::Harnesses, window, cx);
                            });
                        })
                })
                .id1::<RootChangeNoticeId>(change.harness.wire_value());
            window.push_notification(notification, cx);
            self.root_changes_announced.push(change);
        }
    }

    /// "Claude changed backend" with Undo (the primary) and What changed; a change with nothing
    /// to undo offers only What changed (or Show for a skill an agent added).
    fn show_change(notice: &ChangeNotice, window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.weak_entity();
        let key = gpui::SharedString::from(notice.resource_id.to_string());
        let line = notice.line.clone();
        let open_label = if notice.before.is_some() {
            WHAT_CHANGED
        } else {
            SHOW
        };
        let open = {
            let shell = shell.clone();
            let notice = notice.clone();
            let label = format!("{open_label}: {}", notice.line);
            move || {
                let shell = shell.clone();
                let notice = notice.clone();
                Button::new("change-notice-what-changed")
                    .label(open_label)
                    .accessibility_label(label.clone())
                    .on_click(move |_, window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.open_change(&notice, window, cx);
                        });
                    })
            }
        };
        let mut notification = Notification::info(line);
        notification = match notice.undo.clone() {
            Some(undo) => {
                let label = format!("{UNDO}: {}", notice.line);
                let notice = notice.clone();
                notification
                    .content(move |_, _, _| {
                        div()
                            .pt_2()
                            .child(open().ghost().small())
                            .into_any_element()
                    })
                    .action(move |_, _, _| {
                        let shell = shell.clone();
                        let notice = notice.clone();
                        let undo = undo.clone();
                        Button::new("change-notice-undo")
                            .label(UNDO)
                            .accessibility_label(label.clone())
                            .on_click(move |_, window, cx| {
                                let _ = shell.update(cx, |shell, cx| {
                                    shell.resource_route.update(cx, |route, cx| {
                                        route.undo_change(
                                            notice.resource_id.clone(),
                                            notice.name.clone(),
                                            undo.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                });
                            })
                    })
            }
            None => notification.action(move |_, _, _| open()),
        };
        window.push_notification(notification.id1::<ChangeNoticeId>(key), cx);
    }

    /// What changed: the skill's Version history, on the version before the change. Show (a
    /// skill an agent added) opens its details.
    fn open_change(&mut self, notice: &ChangeNotice, window: &mut Window, cx: &mut Context<Self>) {
        self.open_global_search_target(
            GlobalSearchTarget::LibraryResource(notice.resource_id.clone()),
            window,
            cx,
        );
        if let Some(before) = &notice.before {
            self.show_version_history(Some(before.clone()), window, cx);
        }
    }
}
