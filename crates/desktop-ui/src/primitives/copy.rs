//! Copy buttons and their short "Copied" confirmation.

use gpui::{App, Context, ElementId, SharedString, Styled as _, Task};
use gpui_component::{ActiveTheme as _, Icon, IconName, button::Button};
use std::time::Duration;

use super::button::icon_button;

/// The name a copy button takes while it confirms a copy.
pub const COPIED: &str = "Copied";

/// How long a copy button says [`COPIED`] after its copy.
pub const COPIED_DURATION: Duration = Duration::from_secs(2);

/// An icon-only copy button named `label`, or a success-coloured check named [`COPIED`].
///
/// While `copied`, the icon and the name change too, so the confirmation never rests on
/// colour alone. Callers own `on_click`, and keep `copied` in a [`CopiedFeedback`].
pub fn copy_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    copied: bool,
    cx: &App,
) -> Button {
    if copied {
        icon_button(
            id,
            COPIED,
            Icon::new(IconName::Check).text_color(cx.theme().success),
            cx,
        )
    } else {
        icon_button(id, label, IconName::Copy, cx)
    }
}

/// Which of a view's copy buttons confirms a copy, `K` naming the button (`()` for a view with
/// one), until [`COPIED_DURATION`] passes.
///
/// Each copy replaces the timer of the one before, and [`Self::clear`] drops it, so a timer
/// started for an earlier copy, or for what the view showed before, never ends the current
/// confirmation.
pub struct CopiedFeedback<K = ()> {
    shown: Option<(K, Task<()>)>,
}

impl<K> Default for CopiedFeedback<K> {
    fn default() -> Self {
        Self { shown: None }
    }
}

impl<K: PartialEq + 'static> CopiedFeedback<K> {
    /// Confirms the copy `button` made for [`COPIED_DURATION`]; `feedback` finds this value in
    /// the view, to end it.
    pub fn show<V: 'static>(
        &mut self,
        button: K,
        feedback: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) {
        let reset = cx.spawn(async move |view, cx| {
            cx.background_executor().timer(COPIED_DURATION).await;
            let _ = view.update(cx, |view, cx| {
                feedback(view).shown = None;
                cx.notify();
            });
        });
        self.shown = Some((button, reset));
        cx.notify();
    }

    /// Whether `button` confirms a copy now.
    pub fn shows(&self, button: &K) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|(shown, _)| shown == button)
    }

    /// Ends any confirmation now, with its timer.
    pub fn clear(&mut self) {
        self.shown = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{press, rendered_node};
    use gpui::{InteractiveElement as _, prelude::*};
    use gpui::{IntoElement, Render, Role, TestAppContext, Window, div};

    #[derive(Default)]
    struct Harness {
        copied: CopiedFeedback,
        copies: usize,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().tab_group().child(
                copy_button("copy", "Copy prompt", self.copied.shows(&()), cx).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.copies += 1;
                        this.copied.show((), |this: &mut Self| &mut this.copied, cx);
                    }),
                ),
            )
        }
    }

    fn label(cx: &mut gpui::VisualTestContext) -> Option<String> {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            rendered_node(window, "copy").label().map(str::to_owned)
        })
    }

    /// The button is named by what it copies, says Copied once Enter copied, and goes back
    /// after the duration; a second copy restarts the duration rather than ending early on the
    /// first copy's timer.
    #[gpui::test]
    fn a_copy_button_confirms_for_the_duration_of_its_latest_copy(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|_, _| Harness::default());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
            let button = rendered_node(window, "copy");
            assert_eq!(button.role(), Some(Role::Button));
            assert_eq!(button.focused(), Some(true));
        });
        assert_eq!(label(cx).as_deref(), Some("Copy prompt"));

        press(cx, "enter");
        assert_eq!(view.read_with(cx, |view, _| view.copies), 1);
        assert_eq!(label(cx).as_deref(), Some(COPIED));

        cx.executor().advance_clock(COPIED_DURATION / 2);
        press(cx, "enter");
        cx.executor().advance_clock(COPIED_DURATION / 2);
        cx.run_until_parked();
        assert_eq!(label(cx).as_deref(), Some(COPIED));

        cx.executor().advance_clock(COPIED_DURATION / 2);
        cx.run_until_parked();
        assert_eq!(label(cx).as_deref(), Some("Copy prompt"));
    }
}
