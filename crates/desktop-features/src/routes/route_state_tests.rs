//! The read states every route that reads the Library goes through (docs/testing.md, "Routes that
//! read data"), written once. A route's test module describes its nodes in a [`ListStates`] or an
//! [`ItemStates`] and generates one test per transition from it, with the Library's reads faulted
//! as a verify scenario faults them.

use crate::presenters::TRY_AGAIN;
use crate::routes::paged_query_collection::{LOAD_FAILED_DESCRIPTION, REFRESH_FAILED};
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{
    TempLibrary, advance_past_every_retry, advance_quietly, click, drawn, fault, fault_in,
    settle_library,
};
use desktop_app::supervisor::{ApplicationSupervisor, SupervisorHandle};
use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault};
use engine::ids::LibraryId;
use gpui::{Entity, Role, TestAppContext, VisualTestContext};

/// A window on the route, over a Library with something for it to show.
pub(crate) type OpenRoute<'a> = (
    TempLibrary,
    Entity<KitlingDesktop>,
    &'a mut VisualTestContext,
);

/// The element ids and reads of one route's list.
pub(crate) struct ListStates {
    pub(crate) open: for<'a> fn(&'a mut TestAppContext) -> OpenRoute<'a>,
    pub(crate) page_fault: fn(FaultAnswer) -> ReadFault,
    /// Tells the route its list is out of date, so it reads it again.
    pub(crate) invalidate: fn(&SupervisorHandle, &LibraryId),
    pub(crate) rows_drawn: fn(&mut VisualTestContext) -> bool,
    pub(crate) empty: &'static str,
    pub(crate) loading: &'static str,
    pub(crate) load_error: &'static str,
    pub(crate) load_error_title: &'static str,
    pub(crate) retry: &'static str,
    pub(crate) refresh_failed: &'static str,
    pub(crate) refresh_retry: &'static str,
    /// Alerts for other failures, which a failed or busy read never raises.
    pub(crate) alerts: &'static [&'static str],
}

impl ListStates {
    fn assert_no_alert(&self, cx: &mut VisualTestContext) {
        for &alert in self.alerts {
            assert!(!drawn(alert, cx), "{alert} beside the read's own error");
        }
    }

    /// Two seconds in which the list says nothing about a read being retried.
    pub(crate) fn retries_quietly(&self, cx: &mut VisualTestContext) {
        let mut errors = vec![self.load_error, self.refresh_failed, self.empty];
        errors.extend(self.alerts);
        advance_quietly(&errors, 20, cx);
    }

    pub(crate) fn a_first_load_failure_is_never_an_empty_state(&self, cx: &mut TestAppContext) {
        fault(&[(self.page_fault)(FaultAnswer::Fail)], cx);
        let (_library, _, cx) = (self.open)(cx);
        assert!(!drawn(self.empty, cx), "a failed read is not empty");
        self.assert_no_alert(cx);
        cx.update(|window, _| {
            let error = desktop_ui::rendered_node(window, self.load_error);
            assert_eq!(error.role(), Some(Role::Alert));
            assert_eq!(
                error.label(),
                Some(format!("{}. {LOAD_FAILED_DESCRIPTION}", self.load_error_title).as_str())
            );
            let retry = desktop_ui::rendered_node(window, self.retry);
            assert_eq!(retry.role(), Some(Role::Button));
            assert_eq!(retry.label(), Some(TRY_AGAIN));
        });
    }

    pub(crate) fn retrying_clears_the_error(&self, cx: &mut TestAppContext) {
        fault(&[(self.page_fault)(FaultAnswer::Fail)], cx);
        let (_library, _, cx) = (self.open)(cx);
        assert!(drawn(self.load_error, cx));
        fault_in(&[(self.page_fault)(FaultAnswer::Hold)], cx);
        click(self.retry, cx);
        settle_library(cx);
        assert!(!drawn(self.load_error, cx), "retrying clears the error");
        assert!(drawn(self.loading, cx), "and shows the read running");
    }

    pub(crate) fn a_failed_refresh_keeps_the_rows(&self, cx: &mut TestAppContext) {
        let (_library, shell, cx) = (self.open)(cx);
        assert!((self.rows_drawn)(cx));
        fault_in(&[(self.page_fault)(FaultAnswer::Fail)], cx);
        let library = shell.read_with(cx, |shell, cx| {
            shell
                .library
                .read(cx)
                .session()
                .read(cx)
                .subscription()
                .map_or_else(
                    || panic!("the Library is attached"),
                    |subscription| subscription.library_id().clone(),
                )
        });
        cx.update(|_, cx| {
            (self.invalidate)(&cx.global::<ApplicationSupervisor>().handle(), &library);
        });
        settle_library(cx);
        assert!((self.rows_drawn)(cx), "the rows stay");
        assert!(!drawn(self.load_error, cx), "no full-page error");
        self.assert_no_alert(cx);
        cx.update(|window, _| {
            let status = desktop_ui::rendered_node(window, self.refresh_failed);
            assert_eq!(status.role(), Some(Role::Status));
            assert_eq!(status.label(), Some(REFRESH_FAILED));
            assert_eq!(
                desktop_ui::rendered_node(window, self.refresh_retry).label(),
                Some(TRY_AGAIN)
            );
        });
    }

    pub(crate) fn a_busy_list_is_retried_quietly_until_it_loads(&self, cx: &mut TestAppContext) {
        fault(&[(self.page_fault)(FaultAnswer::Busy).times(2)], cx);
        let (_library, _, cx) = (self.open)(cx);
        assert!(!(self.rows_drawn)(cx), "the first read was busy");
        self.retries_quietly(cx);
        assert!((self.rows_drawn)(cx), "the list loads");
    }

    pub(crate) fn a_list_busy_past_every_retry_becomes_an_error(&self, cx: &mut TestAppContext) {
        fault(&[(self.page_fault)(FaultAnswer::Busy)], cx);
        let (_library, _, cx) = (self.open)(cx);
        assert!(!drawn(self.load_error, cx), "busy is not yet a failure");
        advance_past_every_retry(cx);
        assert!(drawn(self.load_error, cx));
        assert!(drawn(self.retry, cx));
    }
}

/// The element ids and read of the one item a route opens beside its list.
pub(crate) struct ItemStates {
    /// Opens the route, which opens its first item.
    pub(crate) open: for<'a> fn(&'a mut TestAppContext) -> OpenRoute<'a>,
    pub(crate) read: ContentRead,
    pub(crate) is_open: fn(&Entity<KitlingDesktop>, &mut VisualTestContext) -> bool,
    /// What the pane shows with nothing open or a read running, never beside the error.
    pub(crate) waiting: &'static str,
    pub(crate) load_error: &'static str,
    pub(crate) retry: &'static str,
    /// Every other error the pane can show.
    pub(crate) alerts: &'static [&'static str],
}

impl ItemStates {
    fn fault(&self, answer: FaultAnswer) -> ReadFault {
        ReadFault::content(self.read, answer)
    }

    fn assert_no_alert(&self, cx: &mut VisualTestContext) {
        for &alert in self.alerts {
            assert!(!drawn(alert, cx), "{alert} beside the read's own error");
        }
    }

    /// Two seconds in which the pane says nothing about a read being retried.
    pub(crate) fn retries_quietly(&self, cx: &mut VisualTestContext) {
        let mut errors = vec![self.load_error];
        errors.extend(self.alerts);
        advance_quietly(&errors, 20, cx);
    }

    /// An item whose read fails says so in its pane, with a way to read it again.
    pub(crate) fn an_item_that_fails_to_open_offers_a_retry(&self, cx: &mut TestAppContext) {
        fault(&[self.fault(FaultAnswer::Fail)], cx);
        let (_library, shell, cx) = (self.open)(cx);
        assert!(!drawn(self.waiting, cx), "the read is over, and failed");
        self.assert_no_alert(cx);
        cx.update(|window, _| {
            let error = desktop_ui::rendered_node(window, self.load_error);
            assert_eq!(error.role(), Some(Role::Alert));
            assert_eq!(
                desktop_ui::rendered_node(window, self.retry).label(),
                Some(TRY_AGAIN)
            );
        });
        assert!(!(self.is_open)(&shell, cx));
        fault_in(&[], cx);
        click(self.retry, cx);
        settle_library(cx);
        assert!((self.is_open)(&shell, cx), "the retry opened it");
        assert!(!drawn(self.load_error, cx));
    }

    pub(crate) fn a_busy_item_opens_once_the_library_has_room(&self, cx: &mut TestAppContext) {
        fault(&[self.fault(FaultAnswer::Busy).times(2)], cx);
        let (_library, shell, cx) = (self.open)(cx);
        assert!(!(self.is_open)(&shell, cx), "the first read was busy");
        self.retries_quietly(cx);
        assert!((self.is_open)(&shell, cx));
    }

    pub(crate) fn an_item_busy_past_every_retry_fails_to_open(&self, cx: &mut TestAppContext) {
        fault(&[self.fault(FaultAnswer::Busy)], cx);
        let (_library, _, cx) = (self.open)(cx);
        assert!(!drawn(self.load_error, cx), "busy is not yet a failure");
        advance_past_every_retry(cx);
        assert!(drawn(self.load_error, cx));
        assert!(drawn(self.retry, cx));
        self.assert_no_alert(cx);
    }
}

/// One test per named transition of `$states`.
macro_rules! route_state_tests {
    ($states:expr; $($transition:ident),+ $(,)?) => {
        $(
            #[gpui::test]
            fn $transition(cx: &mut gpui::TestAppContext) {
                $states.$transition(cx);
            }
        )+
    };
}

/// Every transition of a [`ListStates`].
macro_rules! list_state_tests {
    ($states:expr) => {
        $crate::routes::route_state_tests::route_state_tests!(
            $states;
            a_first_load_failure_is_never_an_empty_state,
            retrying_clears_the_error,
            a_failed_refresh_keeps_the_rows,
            a_busy_list_is_retried_quietly_until_it_loads,
            a_list_busy_past_every_retry_becomes_an_error,
        );
    };
}

/// Every transition of an [`ItemStates`].
macro_rules! item_state_tests {
    ($states:expr) => {
        $crate::routes::route_state_tests::route_state_tests!(
            $states;
            an_item_that_fails_to_open_offers_a_retry,
            a_busy_item_opens_once_the_library_has_room,
            an_item_busy_past_every_retry_fails_to_open,
        );
    };
}

pub(crate) use {item_state_tests, list_state_tests, route_state_tests};
