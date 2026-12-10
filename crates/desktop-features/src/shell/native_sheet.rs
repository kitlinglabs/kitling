//! Native macOS sheet presentation (`WindowKind::Sheet`) for Kitling modals.
//!
//! Each modal sheet opens as a child `NSWindow` attached to its parent window via GPUI's
//! `WindowKind::Sheet(SheetOptions { parent })`. Shared state stays in app-global `Entity`s while
//! the sheet window owns its own `Root` (so popovers, tooltips, and menus inside the sheet work)
//! and `Dialog` key context (`Escape`, `⌘.`, and `Enter`).

use desktop_ui::primitives::sheet_window::sheet_window_chrome;
use gpui::{
    AnyElement, AnyWindowHandle, App, Bounds, Context, FocusHandle, Focusable, IntoElement,
    ParentElement, Pixels, Render, SharedString, Size, Styled, Subscription, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point,
    prelude::*, px, size,
};
use gpui_component::dialog::{Cancel, Confirm};
use gpui_component::notification::Notification;
use gpui_component::{ActiveTheme as _, Root, WindowExt as _};
use std::cell::Cell;
use std::rc::Rc;

use crate::actions::CloseWindow;
use crate::shell::app_menu;

/// Margin preserved around a native sheet relative to its parent window's viewport.
const SHEET_PARENT_INSET_X: f32 = 64.;
const SHEET_PARENT_INSET_Y: f32 = 72.;
const SHEET_MIN_CLAMPED_WIDTH: f32 = 320.;
const SHEET_MIN_CLAMPED_HEIGHT: f32 = 220.;

/// Returns the root host (non-sheet) window handle when `window` is a sheet (or nested sheet),
/// or `window`'s own handle when it is a top-level window.
#[must_use]
pub(crate) fn host_window_handle(window: &Window, cx: &mut App) -> AnyWindowHandle {
    let Some(mut current) = window.sheet_parent() else {
        return window.window_handle();
    };
    while let Ok(Some(parent)) = current.update(cx, |_, w, _| w.sheet_parent()) {
        if parent == current {
            break;
        }
        current = parent;
    }
    current
}

/// Walks attached sheets from `start` to find the topmost open sheet (or `start` itself).
#[must_use]
pub(crate) fn topmost_sheet_or_self(start: AnyWindowHandle, cx: &App) -> AnyWindowHandle {
    let mut current = start;
    while let Some(sheet) = cx.attached_sheet(current) {
        if sheet == current {
            break;
        }
        current = sheet;
    }
    current
}

/// Pushes a toast notification to the root host window so notices survive closing the sheet that
/// produced them.
pub(crate) fn push_host_notification(
    window: &mut Window,
    notification: Notification,
    cx: &mut App,
) {
    let host = host_window_handle(window, cx);
    if host == window.window_handle() {
        window.push_notification(notification, cx);
    } else {
        let _ = host.update(cx, |_, host_window, cx| {
            host_window.push_notification(notification, cx);
        });
    }
}

/// Runs `f` on the root host window (`host_window_handle` if `window` is a sheet, else `window`).
pub(crate) fn with_host_window<R>(
    window: &mut Window,
    cx: &mut App,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Option<R> {
    let host = host_window_handle(window, cx);
    if host == window.window_handle() {
        Some(f(window, cx))
    } else {
        host.update(cx, |_, host_window, cx| f(host_window, cx))
            .ok()
    }
}

/// Spawns a future bound to the root host window (not a transient sheet window) so work
/// initiated from a sheet button or action survives after the sheet closes.
pub(crate) fn spawn_in_host<T, AsyncFn, R>(
    window: &Window,
    cx: &mut Context<T>,
    f: AsyncFn,
) -> Option<gpui::Task<R>>
where
    T: 'static,
    R: 'static,
    AsyncFn: AsyncFnOnce(gpui::WeakEntity<T>, &mut gpui::AsyncWindowContext) -> R + 'static,
{
    let host = host_window_handle(window, cx);
    if host == window.window_handle() {
        Some(cx.spawn_in(window, f))
    } else {
        let entity = cx.weak_entity();
        host.update(cx, |_, host_window, cx| {
            host_window.spawn(cx, async move |async_cx| f(entity, async_cx).await)
        })
        .ok()
    }
}

/// Handle to an open native macOS sheet window.
#[derive(Clone)]
pub(crate) struct NativeSheetHandle {
    window: WindowHandle<Root>,
    parent: AnyWindowHandle,
}

impl NativeSheetHandle {
    #[must_use]
    pub(crate) fn window_handle(&self) -> AnyWindowHandle {
        self.window.into()
    }

    #[must_use]
    pub(crate) fn is_open(&self, cx: &App) -> bool {
        cx.attached_sheet(self.parent) == Some(self.window.into())
    }

    /// Closes this sheet by identity if it is still attached. Returns `true` if it was closed.
    pub(crate) fn close(&self, cx: &mut App) -> bool {
        cx.remove_sheet(self.window.into())
    }
}

type TitleBuilder = Box<dyn Fn(&App) -> SharedString + 'static>;
type HeaderBuilder = Box<dyn Fn(&mut Window, &mut App) -> AnyElement + 'static>;
type BodyBuilder = Box<dyn Fn(&mut Window, &mut App) -> AnyElement + 'static>;
type FooterBuilder = Box<dyn Fn(&mut Window, &mut App) -> AnyElement + 'static>;
type DecisionHandler = Rc<dyn Fn(&mut Window, &mut App) -> bool + 'static>;
type CloseHandler = Rc<dyn Fn(&mut App) + 'static>;
type InitialFocusBuilder = Box<dyn Fn(&mut Window, &mut App) -> Option<FocusHandle> + 'static>;

/// Specification for presenting a native macOS modal sheet attached to a parent window.
#[allow(clippy::struct_excessive_bools)] // Independent native sheet presentation flags.
pub(crate) struct NativeSheetSpec {
    id: SharedString,
    title: TitleBuilder,
    header: Option<HeaderBuilder>,
    show_header: bool,
    body: BodyBuilder,
    footer: Option<FooterBuilder>,
    size: Size<Pixels>,
    min_size: Option<Size<Pixels>>,
    resizable: bool,
    scrollable_body: bool,
    body_inset: bool,
    alert_dialog: bool,
    on_ok: Option<DecisionHandler>,
    on_cancel: Option<DecisionHandler>,
    on_close: Option<CloseHandler>,
    initial_focus: Option<InitialFocusBuilder>,
}

impl NativeSheetSpec {
    #[must_use]
    pub(crate) fn new(
        title: impl Into<SharedString>,
        size: Size<Pixels>,
        body: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        let title = title.into();
        Self::with_dynamic_title(move |_| title.clone(), size, body)
    }

    #[must_use]
    pub(crate) fn with_dynamic_title(
        title: impl Fn(&App) -> SharedString + 'static,
        size: Size<Pixels>,
        body: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            id: "native-sheet".into(),
            title: Box::new(title),
            header: None,
            show_header: true,
            body: Box::new(body),
            footer: None,
            size,
            min_size: None,
            resizable: false,
            scrollable_body: false,
            body_inset: true,
            alert_dialog: false,
            on_ok: None,
            on_cancel: None,
            on_close: None,
            initial_focus: None,
        }
    }

    #[must_use]
    pub(crate) fn id(mut self, id: impl Into<SharedString>) -> Self {
        self.id = id.into();
        self
    }

    #[must_use]
    pub(crate) fn header(
        mut self,
        header: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.header = Some(Box::new(header));
        self
    }
    /// Omits the default title header bar (use when the body draws its own masthead).
    #[must_use]
    pub(crate) const fn no_header(mut self) -> Self {
        self.show_header = false;
        self
    }

    #[must_use]
    pub(crate) fn footer(
        mut self,
        footer: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.footer = Some(Box::new(footer));
        self
    }

    #[must_use]
    pub(crate) const fn min_size(mut self, min_size: Size<Pixels>) -> Self {
        self.min_size = Some(min_size);
        self
    }

    #[must_use]
    pub(crate) const fn resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    #[must_use]
    pub(crate) const fn scrollable_body(mut self, scrollable: bool) -> Self {
        self.scrollable_body = scrollable;
        self
    }

    #[must_use]
    pub(crate) const fn alert_dialog(mut self) -> Self {
        self.alert_dialog = true;
        self
    }

    #[must_use]
    pub(crate) fn on_ok(
        mut self,
        handler: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.on_ok = Some(Rc::new(handler));
        self
    }

    #[must_use]
    pub(crate) fn on_cancel(
        mut self,
        handler: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.on_cancel = Some(Rc::new(handler));
        self
    }

    #[must_use]
    pub(crate) fn on_close(mut self, handler: impl Fn(&mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(handler));
        self
    }

    #[must_use]
    pub(crate) fn initial_focus(
        mut self,
        focus: impl Fn(&mut Window, &mut App) -> Option<FocusHandle> + 'static,
    ) -> Self {
        self.initial_focus = Some(Box::new(focus));
        self
    }
}

/// Clamps `requested` so the sheet sits comfortably inside `parent_viewport` with macOS margins.
#[must_use]
pub(crate) fn clamped_sheet_size(
    requested: Size<Pixels>,
    parent_viewport: Size<Pixels>,
) -> Size<Pixels> {
    let max_width = (parent_viewport.width - px(SHEET_PARENT_INSET_X))
        .max(px(SHEET_MIN_CLAMPED_WIDTH).min(parent_viewport.width));
    let max_height = (parent_viewport.height - px(SHEET_PARENT_INSET_Y))
        .max(px(SHEET_MIN_CLAMPED_HEIGHT).min(parent_viewport.height));
    size(
        requested.width.min(max_width).max(px(1.)),
        requested.height.min(max_height).max(px(1.)),
    )
}

/// Opens a native macOS sheet (`WindowKind::Sheet`) attached to `parent`.
///
/// If `parent` is itself a sheet, attaches to its host window only if free (returns an error if
/// a sheet is already open on the host window, enforcing one sheet at a time).
#[allow(clippy::too_many_lines)] // Window options, deferred first draw, and close-hook registration.
pub(crate) fn open_native_sheet(
    parent: &Window,
    cx: &mut App,
    spec: NativeSheetSpec,
) -> anyhow::Result<NativeSheetHandle> {
    let host_parent = host_window_handle(parent, cx);
    let attach_parent = topmost_sheet_or_self(host_parent, cx);
    let parent_viewport = if parent.window_handle() == host_parent {
        parent.viewport_size()
    } else {
        host_parent
            .update(cx, |_, w, _| w.viewport_size())
            .unwrap_or_else(|_| parent.viewport_size())
    };
    let sheet_size = clamped_sheet_size(spec.size, parent_viewport);
    let min_size = spec.min_size.map(|min| {
        size(
            min.width.min(sheet_size.width),
            min.height.min(sheet_size.height),
        )
    });

    let NativeSheetSpec {
        id,
        title,
        header,
        show_header,
        body,
        footer,
        resizable,
        scrollable_body,
        body_inset,
        alert_dialog,
        on_ok,
        on_cancel,
        on_close,
        initial_focus,
        ..
    } = spec;

    let sheet_window = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: sheet_size,
            })),
            window_min_size: min_size,
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::Sheet(gpui::SheetOptions {
                parent: attach_parent,
            }),
            is_movable: false,
            is_resizable: resizable,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Sheet,
            ..Default::default()
        },
        move |window, cx| {
            let view = cx.new(|cx| NativeSheetView {
                id,
                focus_handle: cx.focus_handle(),
                ready: false,
                title,
                header,
                show_header,
                body,
                footer,
                scrollable_body,
                body_inset,
                alert_dialog,
                on_ok,
                on_cancel,
                menu_guard: None,
            });
            let mount_view = view.clone();
            // Defer mounting content and initial focus until the end of the current effect cycle
            // so entities currently leased by the caller (e.g. `EvalsView::open_sheet`) can be
            // read safely during the sheet's first real draw — which runs right before `present_sheet`.
            window.defer(cx, move |window, cx| {
                let title_text = mount_view.update(cx, |this, cx| {
                    this.ready = true;
                    cx.notify();
                    (this.title)(cx)
                });
                window.set_window_title(title_text.as_ref());
                if window.focused(cx).is_none() {
                    let focus_target = initial_focus
                        .and_then(|builder| builder(window, cx))
                        .unwrap_or_else(|| mount_view.read(cx).focus_handle.clone());
                    focus_target.focus(window, cx);
                }
                window.draw(cx).clear(cx);
            });
            cx.new(|cx| Root::new(view, window, cx).bg(gpui::transparent_black()))
        },
    )?;

    app_menu::sheet_opened(cx);
    let closed_once = Rc::new(Cell::new(false));
    let sheet_id = sheet_window.window_id();
    let on_close_cb = on_close;
    let menu_sub = cx.on_window_closed(move |cx, closed_id| {
        if closed_id == sheet_id && !closed_once.replace(true) {
            app_menu::sheet_closed(cx);
            if let Some(on_close) = &on_close_cb {
                on_close(cx);
            }
        }
    });
    let _ = sheet_window.update(cx, |root, _, cx| {
        if let Ok(view) = root.view().clone().downcast::<NativeSheetView>() {
            view.update(cx, |this, _| {
                this.menu_guard = Some(menu_sub);
            });
        }
    });

    Ok(NativeSheetHandle {
        window: sheet_window,
        parent: attach_parent,
    })
}

#[allow(clippy::struct_excessive_bools)] // Mirrors NativeSheetSpec presentation flags.
struct NativeSheetView {
    id: SharedString,
    focus_handle: FocusHandle,
    ready: bool,
    title: TitleBuilder,
    header: Option<HeaderBuilder>,
    show_header: bool,
    body: BodyBuilder,
    footer: Option<FooterBuilder>,
    scrollable_body: bool,
    body_inset: bool,
    alert_dialog: bool,
    on_ok: Option<DecisionHandler>,
    on_cancel: Option<DecisionHandler>,
    #[allow(dead_code)] // Held for RAII subscription lifetime until the sheet closes.
    menu_guard: Option<Subscription>,
}

impl Focusable for NativeSheetView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl NativeSheetView {
    fn handle_cancel(&self, window: &mut Window, cx: &mut Context<Self>) {
        let should_close = self
            .on_cancel
            .as_ref()
            .is_none_or(|handler| handler(window, cx));
        if should_close {
            window.remove_window();
        }
    }

    fn handle_confirm(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(handler) = &self.on_ok else {
            return;
        };
        if handler(window, cx) {
            window.remove_window();
        }
    }
}

impl Render for NativeSheetView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.ready {
            return div()
                .size_full()
                .key_context("Dialog")
                .track_focus(&self.focus_handle)
                .into_any_element();
        }
        let title_text = (self.title)(cx);
        let body = (self.body)(window, cx);
        let header = self.header.as_ref().map(|build| build(window, cx));
        let footer = self.footer.as_ref().map(|build| build(window, cx));

        let mut chrome = sheet_window_chrome(self.id.clone(), title_text.clone())
            .scrollable_body(self.scrollable_body)
            .body_inset(self.body_inset)
            .body(body);
        if self.alert_dialog {
            chrome = chrome.alert_dialog();
        }
        chrome = match header {
            Some(custom) => chrome.header(custom),
            None if self.show_header => chrome.title(title_text),
            None => chrome,
        };
        if let Some(footer) = footer {
            chrome = chrome.footer(footer);
        }

        div()
            .size_full()
            .key_context("Dialog")
            .track_focus(&self.focus_handle)
            .tab_group()
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                this.handle_cancel(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                this.handle_cancel(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                this.handle_confirm(window, cx);
            }))
            .bg(cx.theme().popover.opacity(0.))
            .child(chrome)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    struct Parent;
    impl Render for Parent {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child("Parent")
        }
    }

    #[test]
    fn sheet_size_clamps_within_parent_margins() {
        let clamped = clamped_sheet_size(size(px(740.), px(840.)), size(px(1280.), px(800.)));
        assert_eq!(clamped, size(px(740.), px(728.)));

        let narrow = clamped_sheet_size(size(px(740.), px(840.)), size(px(760.), px(640.)));
        assert_eq!(narrow, size(px(696.), px(568.)));
    }

    #[gpui::test]
    fn native_sheet_attaches_to_parent_and_restores_active_window_on_close(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let parent = cx.add_window(|window, cx| {
            let view = cx.new(|_| Parent);
            Root::new(view, window, cx)
        });
        let parent_any: AnyWindowHandle = parent.into();

        let sheet = parent
            .update(cx, |_, window, cx| {
                open_native_sheet(
                    window,
                    cx,
                    NativeSheetSpec::new("Test sheet", size(px(480.), px(320.)), |_, _| {
                        div().child("Body").into_any_element()
                    }),
                )
            })
            .unwrap_or_else(|error| panic!("update parent: {error}"))
            .unwrap_or_else(|error| panic!("open sheet: {error}"));

        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.attached_sheet(parent_any), Some(sheet.window_handle()));
            assert_eq!(cx.active_window(), Some(sheet.window_handle()));
        });

        cx.update(|cx| assert!(sheet.close(cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.attached_sheet(parent_any), None);
            assert_eq!(cx.active_window(), Some(parent_any));
        });
    }

    #[gpui::test]
    fn closing_sheet_reentrantly_from_inside_its_own_window_and_replacing_it(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let parent = cx.add_window(|window, cx| {
            let view = cx.new(|_| Parent);
            Root::new(view, window, cx)
        });
        let parent_any: AnyWindowHandle = parent.into();

        let first_slot: Rc<std::cell::RefCell<Option<NativeSheetHandle>>> = Rc::default();
        let second_slot: Rc<std::cell::RefCell<Option<NativeSheetHandle>>> = Rc::default();
        let first_for_ok = Rc::clone(&first_slot);
        let second_for_ok = Rc::clone(&second_slot);
        let first = parent
            .update(cx, |_, window, cx| {
                open_native_sheet(
                    window,
                    cx,
                    NativeSheetSpec::new("First", size(px(400.), px(260.)), |_, _| {
                        div().child("First").into_any_element()
                    })
                    .on_ok(move |window, cx| {
                        if let Some(handle) = first_for_ok.borrow().as_ref() {
                            assert!(handle.close(cx), "re-entrant close succeeds");
                        }
                        let replacement = open_native_sheet(
                            window,
                            cx,
                            NativeSheetSpec::new("Second", size(px(400.), px(260.)), |_, _| {
                                div().child("Second").into_any_element()
                            }),
                        )
                        .unwrap_or_else(|error| panic!("open replacement sheet: {error}"));
                        *second_for_ok.borrow_mut() = Some(replacement);
                        false
                    }),
                )
            })
            .unwrap_or_else(|error| panic!("update parent: {error}"))
            .unwrap_or_else(|error| panic!("open first: {error}"));
        *first_slot.borrow_mut() = Some(first.clone());
        cx.run_until_parked();

        // Dispatch Confirm inside the first sheet window itself.
        let _ = first.window_handle().update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(Confirm { secondary: false }), cx);
        });
        cx.run_until_parked();

        let second = second_slot
            .borrow()
            .clone()
            .unwrap_or_else(|| panic!("replacement sheet opened"));
        cx.update(|cx| {
            assert!(!first.is_open(cx), "first sheet closed");
            assert_eq!(
                cx.attached_sheet(parent_any),
                Some(second.window_handle()),
                "replacement sheet attached directly to host parent"
            );
        });
    }
}
