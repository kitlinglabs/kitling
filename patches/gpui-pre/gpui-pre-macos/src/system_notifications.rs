//! System notifications through the `UNUserNotificationCenter` API.
//!
//! Everything here runs lazily: nothing touches the notification center (and
//! so nothing can trigger the authorization prompt or the framework's
//! not-in-a-bundle abort) until the application posts a notification or
//! registers a response callback.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use block2::RcBlock;
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{
    ForegroundExecutor, SharedString, SystemNotification, SystemNotificationAction,
    SystemNotificationResponse, Task,
};
use objc2::rc::Retained;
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

/// What the main-thread task handles: responses from the delegate and the
/// authorization answer (both on an arbitrary thread), and notifications that
/// can't be delivered (deferred so the callback never runs inside `show`).
enum CenterEvent {
    Response(SystemNotificationResponse),
    Authorized(bool),
    Undeliverable(SystemNotification),
}

pub(crate) struct SystemNotificationState {
    initialized: bool,
    center: Option<Rc<NotificationCenter>>,
    sender: Option<mpsc::UnboundedSender<CenterEvent>>,
    response_callback: Callback<SystemNotificationResponse>,
    undeliverable_callback: Callback<SystemNotification>,
    _event_task: Option<Task<()>>,
}

impl SystemNotificationState {
    pub(crate) fn new() -> Self {
        Self {
            initialized: false,
            center: None,
            sender: None,
            response_callback: Rc::new(RefCell::new(None)),
            undeliverable_callback: Rc::new(RefCell::new(None)),
            _event_task: None,
        }
    }

    pub(crate) fn show(&mut self, executor: &ForegroundExecutor, notification: SystemNotification) {
        self.initialize(executor);
        if let Some(center) = &self.center {
            center.show(notification);
        } else if let Some(sender) = &self.sender {
            sender
                .unbounded_send(CenterEvent::Undeliverable(notification))
                .ok();
        }
    }

    pub(crate) fn dismiss(&mut self, executor: &ForegroundExecutor, tag: &str) {
        self.initialize(executor);
        if let Some(center) = &self.center {
            center.dismiss(tag);
        }
    }

    pub(crate) fn on_response(
        &mut self,
        executor: &ForegroundExecutor,
        callback: Box<dyn FnMut(SystemNotificationResponse)>,
    ) {
        self.initialize(executor);
        *self.response_callback.borrow_mut() = Some(callback);
    }

    pub(crate) fn on_undeliverable(&mut self, callback: Box<dyn FnMut(SystemNotification)>) {
        *self.undeliverable_callback.borrow_mut() = Some(callback);
    }

    fn initialize(&mut self, executor: &ForegroundExecutor) {
        if self.initialized {
            return;
        }
        self.initialized = true;

        let (sender, mut receiver) = mpsc::unbounded();
        self.center = NotificationCenter::new(sender.clone()).map(Rc::new);
        self.sender = Some(sender);

        // Events arrive from the delegate and the authorization completion
        // handler on an arbitrary thread; this task handles them on the main
        // thread.
        let center = self.center.clone();
        let response_callback = self.response_callback.clone();
        let undeliverable_callback = self.undeliverable_callback.clone();
        self._event_task = Some(executor.spawn(async move {
            while let Some(event) = receiver.next().await {
                match event {
                    CenterEvent::Response(response) => call(&response_callback, response),
                    CenterEvent::Authorized(granted) => {
                        let Some(center) = &center else {
                            continue;
                        };
                        for notification in center.answered(granted) {
                            call(&undeliverable_callback, notification);
                        }
                    }
                    CenterEvent::Undeliverable(notification) => {
                        call(&undeliverable_callback, notification);
                    }
                }
            }
        }));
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
    /// The center's `delegate` property is weak; keeping the delegate retained
    /// here keeps response handling alive for the app's lifetime.
    _delegate: Retained<NotificationResponseDelegate>,
    /// The union of every action set registered so far. Categories are shared
    /// by notifications with identical actions because macOS replaces the
    /// entire registered set whenever a category is added.
    categories: RefCell<
        HashMap<Vec<SystemNotificationAction>, (SharedString, Retained<UNNotificationCategory>)>,
    >,
    authorization: RefCell<Authorization>,
    sender: mpsc::UnboundedSender<CenterEvent>,
}

impl NotificationCenter {
    fn new(sender: mpsc::UnboundedSender<CenterEvent>) -> Option<Self> {
        // `UNUserNotificationCenter` raises `NSInternalInconsistencyException`
        // ("bundleProxyForCurrentProcess is nil"), aborting the process, when
        // the binary isn't part of an app bundle — which is how dev builds run
        // via `cargo run`. A bundle identifier is only present when launched
        // from a real `.app`, so use it as the guard.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            log::info!("system notifications disabled: not running from an app bundle");
            return None;
        }

        let center = UNUserNotificationCenter::currentNotificationCenter();
        let delegate = NotificationResponseDelegate::new(sender.clone());
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        Some(Self {
            center,
            _delegate: delegate,
            categories: RefCell::new(HashMap::new()),
            authorization: RefCell::new(Authorization::default()),
            sender,
        })
    }

    fn request_authorization(&self) {
        let sender = self.sender.clone();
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
            sender
                .unbounded_send(CenterEvent::Authorized(granted))
                .ok();
        });
        self.center
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &completion,
            );
    }

    fn show(&self, notification: SystemNotification) {
        let route = self.authorization.borrow_mut().post(notification);
        match route {
            Route::RequestAuthorization => self.request_authorization(),
            Route::Wait => {}
            Route::Post(notification) => self.post(notification),
            Route::Undeliverable(notification) => {
                self.sender
                    .unbounded_send(CenterEvent::Undeliverable(notification))
                    .ok();
            }
        }
    }

    /// Records the authorization answer: posts the notifications that waited
    /// for it when granted, and returns them when not.
    fn answered(&self, granted: bool) -> Vec<SystemNotification> {
        let waiting = self.authorization.borrow_mut().answer(granted);
        if !granted {
            return waiting;
        }
        for notification in waiting {
            self.post(notification);
        }
        Vec::new()
    }

    fn post(&self, notification: SystemNotification) {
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

    fn register_category(&self, actions: &[SystemNotificationAction]) -> SharedString {
        let mut categories = self.categories.borrow_mut();
        if let Some((identifier, _category)) = categories.get(actions) {
            return identifier.clone();
        }

        let identifier =
            SharedString::from(format!("gpui-system-notification-{}", categories.len()));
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

        categories.insert(actions.to_vec(), (identifier.clone(), category));
        let all: Vec<Retained<UNNotificationCategory>> = categories
            .values()
            .map(|(_identifier, category)| category.clone())
            .collect();
        self.center
            .setNotificationCategories(&NSSet::from_retained_slice(&all));
        identifier
    }

    fn dismiss(&self, tag: &str) {
        self.authorization.borrow_mut().dismiss(tag);
        let identifiers = NSArray::from_retained_slice(&[NSString::from_str(tag)]);
        self.center
            .removePendingNotificationRequestsWithIdentifiers(&identifiers);
        self.center
            .removeDeliveredNotificationsWithIdentifiers(&identifiers);
    }
}

/// Where notification authorization stands. Main thread only: the
/// completion handler sends its answer through the event channel.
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
    use super::{Authorization, Route};
    use gpui::SystemNotification;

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
}
