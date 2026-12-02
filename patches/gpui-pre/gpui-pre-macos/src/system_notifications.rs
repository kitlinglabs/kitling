//! System notifications through the `UNUserNotificationCenter` API.
//!
//! Everything here runs lazily: nothing touches the notification center (and
//! so nothing can trigger the authorization prompt or the framework's
//! not-in-a-bundle abort) until the application posts a notification or
//! registers a response callback.
//!
//! Notification-center calls can synchronously wait for the macOS service.
//! A single worker owns the center so those waits never block the UI, while
//! preserving the order of posting and dismissing notifications.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::{Sender, channel};

use block2::RcBlock;
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{
    BackgroundExecutor, ForegroundExecutor, SharedString, SystemNotification,
    SystemNotificationAction, SystemNotificationResponse, Task,
};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{NSArray, NSBundle, NSError, NSObject, NSObjectProtocol, NSSet, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationAction,
    UNNotificationActionOptions, UNNotificationCategory, UNNotificationCategoryOptions,
    UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};

type Callback<T> = Rc<RefCell<Option<Box<dyn FnMut(T)>>>>;

type CommandSender = Sender<(NotificationCommand, oneshot::Sender<()>)>;

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(crate) enum NotificationCommand {
    Show(SystemNotification),
    Dismiss(SharedString),
    /// The authorization answer, sent by the completion handler (on an
    /// arbitrary thread) to the worker that owns the center.
    Authorized(bool),
}

/// What the main-thread task handles: responses from the delegate (on an
/// arbitrary thread), and notifications that can't be delivered (sent by the
/// worker, or deferred so the callback never runs inside `send`).
enum CenterEvent {
    Response(SystemNotificationResponse),
    Undeliverable(SystemNotification),
}

pub(crate) struct SystemNotificationState {
    initialized: bool,
    commands: Option<CommandSender>,
    events: Option<mpsc::UnboundedSender<CenterEvent>>,
    response_callback: Callback<SystemNotificationResponse>,
    undeliverable_callback: Callback<SystemNotification>,
    /// The center's `delegate` property is weak; keeping the delegate retained
    /// here keeps response handling alive for the app's lifetime.
    _delegate: Option<Retained<NotificationResponseDelegate>>,
    _event_task: Option<Task<()>>,
}

impl SystemNotificationState {
    pub(crate) fn new() -> Self {
        Self {
            initialized: false,
            commands: None,
            events: None,
            response_callback: Rc::new(RefCell::new(None)),
            undeliverable_callback: Rc::new(RefCell::new(None)),
            _delegate: None,
            _event_task: None,
        }
    }

    pub(crate) fn send(
        &mut self,
        foreground_executor: &ForegroundExecutor,
        background_executor: &BackgroundExecutor,
        command: NotificationCommand,
    ) -> Task<()> {
        self.initialize(foreground_executor);
        let Some(commands) = &self.commands else {
            // No notification center (not an app bundle, or the worker didn't
            // start): a notification posted now can't be delivered.
            if let (NotificationCommand::Show(notification), Some(events)) =
                (command, &self.events)
            {
                events
                    .unbounded_send(CenterEvent::Undeliverable(notification))
                    .ok();
            }
            return Task::ready(());
        };
        let (completed, completion) = oneshot::channel();
        if let Err(error) = commands.send((command, completed)) {
            log::error!("system notification worker disconnected: {error}");
            return Task::ready(());
        }
        background_executor.spawn(async move {
            if let Err(error) = completion.await {
                log::error!(
                    "system notification worker stopped before completing a command: {error}"
                );
            }
        })
    }

    pub(crate) fn on_response(
        &mut self,
        executor: &ForegroundExecutor,
        callback: Box<dyn FnMut(SystemNotificationResponse)>,
    ) {
        self.initialize(executor);
        *self.response_callback.borrow_mut() = Some(callback);
    }

    /// Registers the callback that receives each notification that can't be
    /// delivered: outside an app bundle, or once authorization was denied or
    /// failed (unsigned and ad-hoc signed builds). It runs on the main thread,
    /// never inside the call that posted the notification.
    pub(crate) fn on_undeliverable(&mut self, callback: Box<dyn FnMut(SystemNotification)>) {
        *self.undeliverable_callback.borrow_mut() = Some(callback);
    }

    fn initialize(&mut self, executor: &ForegroundExecutor) {
        if self.initialized {
            return;
        }
        self.initialized = true;

        // Events arrive from the delegate and the worker on arbitrary threads;
        // this task hands them to the registered callbacks on the main thread.
        let (events, mut receiver) = mpsc::unbounded();
        let response_callback = self.response_callback.clone();
        let undeliverable_callback = self.undeliverable_callback.clone();
        self._event_task = Some(executor.spawn(async move {
            while let Some(event) = receiver.next().await {
                match event {
                    CenterEvent::Response(response) => call(&response_callback, response),
                    CenterEvent::Undeliverable(notification) => {
                        call(&undeliverable_callback, notification);
                    }
                }
            }
        }));
        self.events = Some(events.clone());

        // UserNotifications aborts outside an app bundle. Checking the bundle
        // does not contact the notification service.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            log::info!("system notifications disabled: not running from an app bundle");
            return;
        }

        // Install the delegate before returning so a response delivered right
        // after registration (e.g. the click that launched the app) has
        // somewhere to go. Setting the delegate doesn't wait on the
        // notification service, unlike the calls handled by the worker.
        let delegate = autoreleasepool(|_| {
            let delegate = NotificationResponseDelegate::new(events.clone());
            UNUserNotificationCenter::currentNotificationCenter()
                .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            delegate
        });
        self._delegate = Some(delegate);

        let (commands, pending_commands) = channel::<(NotificationCommand, oneshot::Sender<()>)>();
        let worker_commands = commands.clone();
        let worker = std::thread::Builder::new()
            .name("system-notifications".into())
            .spawn(move || {
                let mut center =
                    autoreleasepool(|_| NotificationCenter::new(worker_commands, events));
                for (command, completed) in pending_commands {
                    autoreleasepool(|_| match command {
                        NotificationCommand::Show(notification) => center.show(notification),
                        NotificationCommand::Dismiss(tag) => center.dismiss(&tag),
                        NotificationCommand::Authorized(granted) => center.answered(granted),
                    });
                    // The caller may stop waiting without cancelling the operation.
                    _ = completed.send(());
                }
            });
        if let Err(error) = worker {
            log::error!("failed to start system notification worker: {error}");
            return;
        }
        self.commands = Some(commands);
    }
}

/// Calls the registered callback, if any. It is taken out for the call: it may
/// re-enter the platform (e.g. to dismiss the notification it was told about,
/// or post another) or replace itself.
fn call<T>(callback: &Callback<T>, value: T) {
    let taken = callback.borrow_mut().take();
    if let Some(mut taken) = taken {
        taken(value);
        callback.borrow_mut().get_or_insert(taken);
    }
}

struct NotificationCenter {
    center: Retained<UNUserNotificationCenter>,
    /// The union of every action set registered so far. Categories are shared
    /// by notifications with identical actions because macOS replaces the
    /// entire registered set whenever a category is added.
    categories:
        HashMap<Vec<SystemNotificationAction>, (SharedString, Retained<UNNotificationCategory>)>,
    authorization: Authorization,
    /// The worker's own command channel, for the authorization answer.
    commands: CommandSender,
    events: mpsc::UnboundedSender<CenterEvent>,
}

impl NotificationCenter {
    fn new(commands: CommandSender, events: mpsc::UnboundedSender<CenterEvent>) -> Self {
        Self {
            center: UNUserNotificationCenter::currentNotificationCenter(),
            categories: HashMap::new(),
            authorization: Authorization::default(),
            commands,
            events,
        }
    }

    fn request_authorization(&self) {
        let commands = self.commands.clone();
        // Runs once, on an arbitrary thread.
        let completion = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            // SAFETY: when non-null, `error` is a valid `NSError` for the
            // duration of the callback.
            let error = unsafe { error.as_ref() };
            let granted = error.is_none() && granted.as_bool();
            if !granted {
                // Unsigned and ad-hoc signed bundles get "notifications not
                // allowed" (UNErrorDomain code 1); every notification goes to
                // the undeliverable callback from now on.
                match error {
                    Some(error) => log::info!(
                        "system notifications unavailable (authorization failed: {}); \
                         expected for unsigned or ad-hoc signed builds",
                        error.localizedDescription()
                    ),
                    None => log::info!(
                        "system notifications unavailable: authorization denied \
                         (or not allowed for an unsigned or ad-hoc signed build)"
                    ),
                }
            }
            // Nobody waits for this command to complete.
            let (completed, _) = oneshot::channel();
            commands
                .send((NotificationCommand::Authorized(granted), completed))
                .ok();
        });
        self.center
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &completion,
            );
    }

    fn show(&mut self, notification: SystemNotification) {
        match self.authorization.post(notification) {
            Route::RequestAuthorization => self.request_authorization(),
            Route::Wait => {}
            Route::Post(notification) => self.post(notification),
            Route::Undeliverable(notification) => self.undeliverable(notification),
        }
    }

    /// Records the authorization answer: posts the notifications that waited
    /// for it when granted, and reports them undeliverable when not.
    fn answered(&mut self, granted: bool) {
        for notification in self.authorization.answer(granted) {
            if granted {
                self.post(notification);
            } else {
                self.undeliverable(notification);
            }
        }
    }

    fn undeliverable(&self, notification: SystemNotification) {
        self.events
            .unbounded_send(CenterEvent::Undeliverable(notification))
            .ok();
    }

    fn post(&mut self, notification: SystemNotification) {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&notification.title));
        content.setBody(&NSString::from_str(&notification.body));
        if !notification.actions.is_empty() {
            let category_identifier = self.register_category(&notification.actions);
            content.setCategoryIdentifier(&NSString::from_str(&category_identifier));
        }

        // A nil trigger delivers immediately. Reusing the tag as the request
        // identifier makes a newer notification for the same tag replace the
        // older one.
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&notification.tag),
            &content,
            None,
        );
        let completion = RcBlock::new(|error: *mut NSError| {
            // SAFETY: when non-null, `error` is a valid `NSError` for the
            // duration of the callback.
            if let Some(error) = unsafe { error.as_ref() } {
                log::warn!(
                    "failed to deliver system notification: {}",
                    error.localizedDescription()
                );
            }
        });
        self.center
            .addNotificationRequest_withCompletionHandler(&request, Some(&completion));
    }

    fn register_category(&mut self, actions: &[SystemNotificationAction]) -> SharedString {
        if let Some((identifier, _category)) = self.categories.get(actions) {
            return identifier.clone();
        }

        let identifier = SharedString::from(format!(
            "gpui-system-notification-{}",
            self.categories.len()
        ));
        let platform_actions: Vec<Retained<UNNotificationAction>> = actions
            .iter()
            .map(|action| {
                UNNotificationAction::actionWithIdentifier_title_options(
                    &NSString::from_str(&action.id),
                    &NSString::from_str(&action.label),
                    UNNotificationActionOptions::empty(),
                )
            })
            .collect();
        let category =
            UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
                &NSString::from_str(&identifier),
                &NSArray::from_retained_slice(&platform_actions),
                &NSArray::new(),
                UNNotificationCategoryOptions::empty(),
            );

        self.categories
            .insert(actions.to_vec(), (identifier.clone(), category));
        let all: Vec<Retained<UNNotificationCategory>> = self
            .categories
            .values()
            .map(|(_identifier, category)| category.clone())
            .collect();
        self.center
            .setNotificationCategories(&NSSet::from_retained_slice(&all));
        identifier
    }

    fn dismiss(&mut self, tag: &str) {
        self.authorization.dismiss(tag);
        let identifiers = NSArray::from_retained_slice(&[NSString::from_str(tag)]);
        self.center
            .removePendingNotificationRequestsWithIdentifiers(&identifiers);
        self.center
            .removeDeliveredNotificationsWithIdentifiers(&identifiers);
    }
}

/// Where notification authorization stands. Owned by the worker: the
/// completion handler sends its answer through the command channel.
#[derive(Default)]
enum Authorization {
    #[default]
    Unrequested,
    /// Asked; these notifications wait for the answer, so the first one after
    /// launch is neither posted into an undecided request nor lost.
    Pending(Vec<SystemNotification>),
    Granted,
    /// Denied, or failed (unsigned and ad-hoc signed builds).
    Unavailable,
}

/// What to do with a notification being posted.
#[derive(Debug, PartialEq)]
enum Route {
    /// It waits; ask for authorization (the first post).
    RequestAuthorization,
    /// It waits for the answer already asked for.
    Wait,
    Post(SystemNotification),
    Undeliverable(SystemNotification),
}

impl Authorization {
    fn post(&mut self, notification: SystemNotification) -> Route {
        match self {
            Self::Unrequested => {
                *self = Self::Pending(vec![notification]);
                Route::RequestAuthorization
            }
            Self::Pending(waiting) => {
                // A newer notification for the same tag replaces the older
                // one, as it would once posted.
                waiting.retain(|waiting| waiting.tag != notification.tag);
                waiting.push(notification);
                Route::Wait
            }
            Self::Granted => Route::Post(notification),
            Self::Unavailable => Route::Undeliverable(notification),
        }
    }

    /// Records the answer and returns the notifications that waited for it.
    /// Only the first answer counts.
    fn answer(&mut self, granted: bool) -> Vec<SystemNotification> {
        let Self::Pending(waiting) = self else {
            return Vec::new();
        };
        let waiting = std::mem::take(waiting);
        *self = if granted {
            Self::Granted
        } else {
            Self::Unavailable
        };
        waiting
    }

    fn dismiss(&mut self, tag: &str) {
        if let Self::Pending(waiting) = self {
            waiting.retain(|waiting| waiting.tag != tag);
        }
    }
}

struct DelegateIvars {
    sender: mpsc::UnboundedSender<CenterEvent>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements and
    // `NotificationResponseDelegate` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = DelegateIvars]
    struct NotificationResponseDelegate;

    unsafe impl NSObjectProtocol for NotificationResponseDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NotificationResponseDelegate {
        // Called when the user activates a delivered notification, possibly on
        // a non-main thread; the channel hop hands the response to the
        // foreground task holding the receiver.
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive_notification_response(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &block2::DynBlock<dyn Fn()>,
        ) {
            let tag = response.notification().request().identifier().to_string();
            let action = response.actionIdentifier();
            // The other well-known identifier, `UNNotificationDismissActionIdentifier`,
            // is only delivered for categories opting into dismiss callbacks,
            // which we never request.
            let action_id = if &*action == unsafe { UNNotificationDefaultActionIdentifier } {
                None
            } else {
                Some(SharedString::from(action.to_string()))
            };
            self.ivars()
                .sender
                .unbounded_send(CenterEvent::Response(SystemNotificationResponse {
                    tag: SharedString::from(tag),
                    action_id,
                }))
                .ok();
            completion_handler.call(());
        }

        // Without this, macOS suppresses banners while the app is frontmost.
        // Posting is the application's decision; whether the app is focused is
        // its criterion to apply, not the platform's.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present_notification(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion_handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            completion_handler
                .call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List,));
        }
    }
);

impl NotificationResponseDelegate {
    fn new(sender: mpsc::UnboundedSender<CenterEvent>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars { sender });
        // SAFETY: `NSObject`'s `init` is its designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt as _;

    #[gpui::test]
    async fn test_notification_commands_do_not_wait_for_the_service(cx: &mut gpui::TestAppContext) {
        let (sender, receiver) = channel();
        let mut state = SystemNotificationState {
            initialized: true,
            commands: Some(sender),
            ..SystemNotificationState::new()
        };
        let notification = SystemNotification {
            tag: "thread".into(),
            title: "Finished".into(),
            body: "Ready for input".into(),
            actions: vec![],
        };

        // No service consumes commands until after every UI call has returned.
        let mut tasks = [
            state.send(
                &cx.foreground_executor,
                &cx.background_executor,
                NotificationCommand::Show(notification.clone()),
            ),
            state.send(
                &cx.foreground_executor,
                &cx.background_executor,
                NotificationCommand::Dismiss("thread".into()),
            ),
            state.send(
                &cx.foreground_executor,
                &cx.background_executor,
                NotificationCommand::Show(notification.clone()),
            ),
        ];
        for task in &mut tasks {
            assert!(task.now_or_never().is_none());
        }

        let (commands, completions): (Vec<_>, Vec<_>) = receiver.try_iter().unzip();
        assert_eq!(
            commands,
            vec![
                NotificationCommand::Show(notification.clone()),
                NotificationCommand::Dismiss("thread".into()),
                NotificationCommand::Show(notification),
            ]
        );
        for completed in completions {
            completed
                .send(())
                .expect("caller is waiting for completion");
        }
        for task in tasks {
            task.await;
        }
    }


    fn notification(tag: &str, title: &str) -> SystemNotification {
        SystemNotification {
            tag: tag.to_string().into(),
            title: title.to_string().into(),
            body: "Body".into(),
            actions: Vec::new(),
        }
    }

    #[test]
    fn notifications_wait_while_authorization_is_pending() {
        let mut authorization = Authorization::default();
        assert_eq!(
            authorization.post(notification("a", "First")),
            Route::RequestAuthorization
        );
        assert_eq!(authorization.post(notification("b", "Second")), Route::Wait);
        assert_eq!(authorization.post(notification("a", "Newer")), Route::Wait);
        assert_eq!(authorization.post(notification("c", "Dismissed")), Route::Wait);
        authorization.dismiss("c");

        assert_eq!(
            authorization.answer(true),
            [notification("b", "Second"), notification("a", "Newer")]
        );
    }

    #[test]
    fn granted_authorization_posts_from_then_on() {
        let mut authorization = Authorization::default();
        authorization.post(notification("a", "First"));
        assert_eq!(authorization.answer(true), [notification("a", "First")]);

        assert_eq!(
            authorization.post(notification("b", "Second")),
            Route::Post(notification("b", "Second"))
        );
        assert!(authorization.answer(false).is_empty(), "only the first answer counts");
        assert_eq!(
            authorization.post(notification("c", "Third")),
            Route::Post(notification("c", "Third"))
        );
    }

    #[test]
    fn denied_authorization_routes_every_notification_to_the_fallback() {
        let mut authorization = Authorization::default();
        authorization.post(notification("a", "First"));
        authorization.post(notification("b", "Second"));
        assert_eq!(
            authorization.answer(false),
            [notification("a", "First"), notification("b", "Second")]
        );

        assert_eq!(
            authorization.post(notification("c", "Third")),
            Route::Undeliverable(notification("c", "Third"))
        );
        assert!(authorization.answer(true).is_empty(), "only the first answer counts");
        assert_eq!(
            authorization.post(notification("d", "Fourth")),
            Route::Undeliverable(notification("d", "Fourth"))
        );
    }

    #[gpui::test]
    async fn test_notifications_without_a_center_are_undeliverable(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut state = SystemNotificationState::new();
        let undeliverable = Rc::new(RefCell::new(Vec::new()));
        state.on_undeliverable(Box::new({
            let undeliverable = undeliverable.clone();
            move |notification| undeliverable.borrow_mut().push(notification)
        }));
        // Test binaries don't run from an app bundle: no center is created.
        state
            .send(
                &cx.foreground_executor,
                &cx.background_executor,
                NotificationCommand::Show(notification("a", "First")),
            )
            .await;
        assert!(
            undeliverable.borrow().is_empty(),
            "the callback never runs inside the call that posted"
        );
        cx.run_until_parked();
        assert_eq!(*undeliverable.borrow(), [notification("a", "First")]);
    }
}
