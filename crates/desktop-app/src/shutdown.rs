//! Coordinates asynchronous background drains during application quit.
//!
//! GPUI runs every `on_app_quit` callback synchronously first, then polls all returned futures
//! concurrently inside `block_with_timeout`. Subsystems that drain background work on quit
//! claim a [`ShutdownToken`] synchronously via [`track`] and hold it inside their quit future.
//! The composition root calls [`prepare_wait`] synchronously and awaits [`ShutdownWait::wait`]
//! before flushing logs and clearing the session marker, so logs stay open until every
//! background drain finishes without subsystems knowing about each other.

use std::sync::{Arc, Mutex, PoisonError};

use async_channel::{Receiver, Sender};
use gpui::{App, Global};

/// Process-wide barrier that settles once every subsystem's quit drain drops its [`ShutdownToken`].
pub struct ShutdownDrain {
    master: Arc<Mutex<Option<Sender<()>>>>,
    done: Receiver<()>,
}

impl Global for ShutdownDrain {}

/// Held by a subsystem's `on_app_quit` future until its background drain finishes.
pub struct ShutdownToken {
    _sender: Sender<()>,
}

/// Awaited by the composition root's `on_app_quit` future before flushing logs.
pub struct ShutdownWait {
    master: Arc<Mutex<Option<Sender<()>>>>,
    done: Receiver<()>,
}

impl ShutdownDrain {
    /// Installs the shutdown barrier for the process. Later calls change nothing.
    pub fn install(cx: &mut App) {
        if cx.has_global::<Self>() {
            return;
        }
        let (sender, done) = async_channel::bounded(1);
        cx.set_global(Self {
            master: Arc::new(Mutex::new(Some(sender))),
            done,
        });
    }
}

/// Claims a drain token during the synchronous phase of `on_app_quit`.
///
/// Returns `None` when [`ShutdownDrain`] is not installed (for example in isolated unit tests).
#[must_use]
pub fn track(cx: &App) -> Option<ShutdownToken> {
    let drain = cx.try_global::<ShutdownDrain>()?;
    let sender = drain
        .master
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .cloned()?;
    Some(ShutdownToken { _sender: sender })
}

/// Prepares a handle that waits for every tracked drain to finish.
///
/// Call this synchronously inside the composition root's `on_app_quit` callback and await
/// [`ShutdownWait::wait`] inside the returned future. Deferring master-sender release until
/// [`ShutdownWait::wait`] is polled makes the barrier independent of `on_app_quit` registration
/// order: every synchronous `on_app_quit` callback has already claimed its token before any quit
/// future is polled.
#[must_use]
pub fn prepare_wait(cx: &App) -> Option<ShutdownWait> {
    let drain = cx.try_global::<ShutdownDrain>()?;
    Some(ShutdownWait {
        master: Arc::clone(&drain.master),
        done: drain.done.clone(),
    })
}

impl ShutdownWait {
    /// Releases the barrier's master sender and waits until all tracked [`ShutdownToken`]s drop.
    pub async fn wait(self) {
        self.master
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let _ = self.done.recv().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};
    use std::cell::Cell;
    use std::rc::Rc;

    #[gpui::test]
    fn waits_for_all_tracked_drains_regardless_of_registration_order(cx: &TestAppContext) {
        let (release_first, gate_first) = async_channel::bounded::<()>(1);
        let (release_second, gate_second) = async_channel::bounded::<()>(1);
        let finished = Rc::new(Cell::new(false));
        let finished_flag = Rc::clone(&finished);

        let wait_future = cx.update(|cx| {
            ShutdownDrain::install(cx);
            // Composition root prepares its wait BEFORE subsystems claim tokens.
            let wait = prepare_wait(cx).unwrap_or_else(|| panic!("missing shutdown wait"));
            let first = track(cx).unwrap_or_else(|| panic!("missing first token"));
            let second = track(cx).unwrap_or_else(|| panic!("missing second token"));

            cx.background_spawn(async move {
                let _token = first;
                let _ = gate_first.recv().await;
            })
            .detach();
            cx.background_spawn(async move {
                let _token = second;
                let _ = gate_second.recv().await;
            })
            .detach();

            cx.background_spawn(async move {
                wait.wait().await;
            })
        });

        cx.update(|cx| {
            cx.spawn(async move |_| {
                wait_future.await;
                finished_flag.set(true);
            })
            .detach();
        });

        cx.run_until_parked();
        assert!(!finished.get(), "barrier settled while both drains ran");

        drop(release_first);
        cx.run_until_parked();
        assert!(!finished.get(), "barrier settled while second drain ran");

        drop(release_second);
        cx.run_until_parked();
        assert!(
            finished.get(),
            "barrier did not settle after all tokens dropped"
        );
    }

    #[gpui::test]
    fn settles_immediately_when_no_subsystem_tracks_a_drain(cx: &TestAppContext) {
        let wait = cx.update(|cx| {
            ShutdownDrain::install(cx);
            prepare_wait(cx).unwrap_or_else(|| panic!("missing shutdown wait"))
        });
        cx.foreground_executor().block_test(wait.wait());
    }
}
