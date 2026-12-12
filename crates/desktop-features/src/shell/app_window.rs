use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, IntoElement, Pixels, Render, Size, Subscription,
    Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, div, point, prelude::*, px,
    size,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme, Root, WindowExt as _};
use runtime::preferences::WindowFrame;

use crate::debounce::Debounced;
use crate::shell::desktop_render::MutationProgressView;
use crate::shell::desktop_shell::KitlingDesktop;
use desktop_app::diagnostics::{self, Milestone};

pub(crate) mod sidebar_surface_policy {
    use gpui::{Hsla, WindowBackgroundAppearance, transparent_black};

    /// Translucent scrim painted once over macOS's `NSVisualEffectMaterial::Sidebar` backdrop.
    /// Keeps bare-wallpaper translucency visible while compressing bright/dark behind-window
    /// spikes so sidebar foreground and secondary ink hold WCAG AA contrast.
    const DARK_NATIVE_SCRIM_ALPHA: f32 = 0.34;
    const LIGHT_NATIVE_SCRIM_ALPHA: f32 = 0.20;

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub enum SidebarSurfaceMode {
        Native,
        #[default]
        Solid,
    }

    impl SidebarSurfaceMode {
        pub(crate) const fn from_effective_appearance(
            appearance: WindowBackgroundAppearance,
        ) -> Self {
            match appearance {
                WindowBackgroundAppearance::Sidebar => Self::Native,
                _ => Self::Solid,
            }
        }

        pub(crate) const fn is_native(self) -> bool {
            matches!(self, Self::Native)
        }

        /// Background for the window `Root`: fully transparent in `Native` mode so `AppKit`'s
        /// `NSVisualEffectView` reaches the sidebar column while opaque content covers the rest.
        pub(crate) const fn window_background(self, solid: Hsla) -> Hsla {
            if self.is_native() {
                transparent_black()
            } else {
                solid
            }
        }

        /// Background for the full-height sidebar column (titlebar strip + nav body): a single
        /// light scrim over the native backdrop, or the solid theme sidebar surface when opaque.
        pub(crate) fn sidebar_background(self, sidebar: Hsla, is_dark: bool) -> Hsla {
            if self.is_native() {
                sidebar.opacity(if is_dark {
                    DARK_NATIVE_SCRIM_ALPHA
                } else {
                    LIGHT_NATIVE_SCRIM_ALPHA
                })
            } else {
                sidebar
            }
        }

        /// Background for inner sidebar views (`sidebar_frame` and `Sidebar`): transparent in
        /// `Native` mode so they do not stack additional scrim layers below the titlebar strip.
        pub(crate) const fn sidebar_child_background(self, solid: Hsla) -> Hsla {
            if self.is_native() {
                transparent_black()
            } else {
                solid
            }
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_effective_sidebar_uses_native_surfaces() {
            assert_eq!(
                SidebarSurfaceMode::from_effective_appearance(WindowBackgroundAppearance::Sidebar),
                SidebarSurfaceMode::Native
            );

            for appearance in [
                WindowBackgroundAppearance::Opaque,
                WindowBackgroundAppearance::Transparent,
                WindowBackgroundAppearance::Blurred,
                WindowBackgroundAppearance::MicaBackdrop,
                WindowBackgroundAppearance::MicaAltBackdrop,
                WindowBackgroundAppearance::Sheet,
            ] {
                assert_eq!(
                    SidebarSurfaceMode::from_effective_appearance(appearance),
                    SidebarSurfaceMode::Solid
                );
            }
        }

        /// Guards the vendored gpui-pre patch (patches/gpui-pre): upstream gpui-pre has neither
        /// the `Sidebar` variant nor `effective`, so this stops compiling if the
        /// `[patch.crates-io]` entries stop applying.
        #[test]
        fn vendored_gpui_pre_patch_provides_the_sidebar_backdrop() {
            assert_eq!(
                WindowBackgroundAppearance::Sidebar.effective(true),
                WindowBackgroundAppearance::Sidebar
            );
            assert_eq!(
                WindowBackgroundAppearance::Sidebar.effective(false),
                WindowBackgroundAppearance::Opaque
            );
        }

        #[test]
        fn native_sidebar_paints_one_translucent_scrim_without_stacking_children() {
            let sidebar = gpui::hsla(0.08, 0.04, 0.11, 1.0);
            let dark_scrim = SidebarSurfaceMode::Native.sidebar_background(sidebar, true);
            let light_scrim = SidebarSurfaceMode::Native.sidebar_background(sidebar, false);

            assert!(dark_scrim.a > light_scrim.a);
            assert!(light_scrim.a > 0.0 && dark_scrim.a < 1.0);
            assert_eq!(SidebarSurfaceMode::Native.window_background(sidebar).a, 0.0);
            assert_eq!(
                SidebarSurfaceMode::Native
                    .sidebar_child_background(sidebar)
                    .a,
                0.0
            );

            assert_eq!(
                SidebarSurfaceMode::Solid.sidebar_background(sidebar, true),
                sidebar
            );
            assert_eq!(
                SidebarSurfaceMode::Solid.sidebar_background(sidebar, false),
                sidebar
            );
            assert_eq!(
                SidebarSurfaceMode::Solid.window_background(sidebar),
                sidebar
            );
            assert_eq!(
                SidebarSurfaceMode::Solid.sidebar_child_background(sidebar),
                sidebar
            );
        }
    }
}

use sidebar_surface_policy::SidebarSurfaceMode;

pub(crate) struct AppFrame {
    content: Entity<KitlingDesktop>,
    mutation_progress: Entity<MutationProgressView>,
    _window_bounds: Option<Subscription>,
}

impl AppFrame {
    pub(crate) fn new(content: Entity<KitlingDesktop>, cx: &App) -> Self {
        let mutation_progress = content.read(cx).mutation_progress().clone();
        Self {
            content,
            mutation_progress,
            _window_bounds: None,
        }
    }
}

fn save_window_frame_on_move(window: &mut Window, cx: &Context<AppFrame>) -> Subscription {
    let mut debounce = Debounced::default();
    cx.observe_window_bounds(window, move |_, window, cx| {
        let frame = window_frame_of(window);
        debounce.schedule(WINDOW_FRAME_SAVE_DELAY, cx, move |_, cx| {
            desktop_app::preference_writer::save_window_frame(frame, cx);
        });
    })
}

impl Render for AppFrame {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The frame-rate HUD is drawn over the shell, on every draw of the frame.
        #[cfg(feature = "dev-fps")]
        let fps_overlay = self.content.read(cx).render_fps_overlay();
        #[cfg(not(feature = "dev-fps"))]
        let fps_overlay: Option<gpui::AnyElement> = None;
        // While a dialog or sheet is open, the window behind it is hidden from assistive
        // technology, as a modal's background is: a screen reader stays in the dialog.
        let modal_open = window.has_active_dialog(cx)
            || window.has_active_sheet(cx)
            || window.attached_sheet(cx).is_some()
            || window.has_active_prompt();
        div()
            .size_full()
            .child(
                div()
                    .id("app-content")
                    .test_support()
                    .aria_hidden(modal_open)
                    .size_full()
                    .relative()
                    // Not cached: GPUI reuses a cached view only when no view inside it
                    // notified, so a cached shell would re-render every pane whenever one of
                    // them changed. The shell's render only places its panes, which are the
                    // cached views; its root fills the frame.
                    .child(self.content.clone())
                    // Beside the shell rather than inside it, and drawn over its top edge, so the
                    // bar's animation frames re-render only the bar.
                    .child(self.mutation_progress.clone()),
            )
            .children(fps_overlay)
    }
}

pub fn open_main_window(
    data_root: Option<PathBuf>,
    fresh_library: bool,
    cx: &mut App,
) -> Result<()> {
    diagnostics::event(Milestone::WindowRequested);
    gpui::set_window_creation_observer(|step| {
        diagnostics::event(match step {
            gpui::WindowCreationStep::RendererReady => Milestone::WindowRendererReady,
            gpui::WindowCreationStep::OrderedFront => Milestone::WindowOrderedFront,
            gpui::WindowCreationStep::DisplayLinkStarted => Milestone::WindowDisplayLinkStarted,
        });
    });
    let centered = Bounds::centered(None, size(px(1440.), px(900.)), cx);
    let displays = cx
        .displays()
        .iter()
        .map(|display| display.bounds())
        .collect::<Vec<_>>();
    let bounds = desktop_app::preference_writer::window_frame(cx)
        .and_then(|frame| restored_window_bounds(frame, &displays))
        .unwrap_or(centered);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(MIN_WINDOW_SIZE),
            titlebar: Some(crate::shell::layout::window_titlebar_options()),
            app_owns_titlebar_drag: true,
            window_background: WindowBackgroundAppearance::Sidebar,
            app_id: Some("ai.kitling.desktop".into()),
            ..Default::default()
        },
        move |window, cx| {
            diagnostics::event(Milestone::WindowPlatformReady);
            window.set_window_title("Kitling");
            let sidebar_surface_mode =
                SidebarSurfaceMode::from_effective_appearance(window.background_appearance());
            let view = cx.new(|cx| {
                KitlingDesktop::new(data_root, fresh_library, sidebar_surface_mode, window, cx)
            });
            crate::shell::editor_lifecycle::register_window(&view, window, cx);
            let frame = cx.new(|cx| AppFrame {
                _window_bounds: Some(save_window_frame_on_move(window, cx)),
                ..AppFrame::new(view, cx)
            });
            // The first window since an update shows what changed, once its root is in place.
            crate::routes::settings::whats_new::show_after_update(window, cx);
            diagnostics::event(Milestone::WindowRootCreated);
            cx.new(|cx| {
                let background = sidebar_surface_mode.window_background(cx.theme().background);
                Root::new(frame, window, cx).bg(background)
            })
        },
    )?;
    crate::shell::menu_bar::MenuBarHost::mark_window_opened(cx);
    cx.activate(true);
    Ok(())
}

const MIN_WINDOW_SIZE: Size<Pixels> = Size {
    width: px(720.),
    height: px(560.),
};

/// How long a window must stay put before its frame is saved.
const WINDOW_FRAME_SAVE_DELAY: Duration = Duration::from_millis(500);

const TITLE_STRIP_HEIGHT: f32 = 28.;

fn window_frame_of(window: &Window) -> WindowFrame {
    let bounds = window.window_bounds().get_bounds();
    WindowFrame {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
    }
}

pub(crate) fn remember_window_frame(window: &Window, cx: &mut App) {
    desktop_app::preference_writer::save_window_frame(window_frame_of(window), cx);
}

/// `frame` as the new window's bounds, when the middle of its title strip is on one of
/// `displays`, so the window can be seen and dragged; `None` (open centered) otherwise. A frame
/// below the minimum size grows to it.
fn restored_window_bounds(
    frame: WindowFrame,
    displays: &[Bounds<Pixels>],
) -> Option<Bounds<Pixels>> {
    let bounds = Bounds {
        origin: point(px(frame.x), px(frame.y)),
        size: size(
            px(frame.width).max(MIN_WINDOW_SIZE.width),
            px(frame.height).max(MIN_WINDOW_SIZE.height),
        ),
    };
    let grip = point(
        px(frame.x + frame.width / 2.),
        px(frame.y + TITLE_STRIP_HEIGHT / 2.),
    );
    displays
        .iter()
        .any(|display| display.contains(&grip))
        .then_some(bounds)
}

#[cfg(test)]
mod window_frame_tests {
    use super::*;

    fn display(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(width), px(height)),
        }
    }

    #[test]
    fn a_saved_frame_on_a_current_display_is_restored() {
        let displays = [
            display(0., 0., 1512., 982.),
            display(1512., 0., 2560., 1440.),
        ];
        let frame = WindowFrame {
            x: 1700.,
            y: 100.,
            width: 1200.,
            height: 800.,
        };
        assert_eq!(
            restored_window_bounds(frame, &displays),
            Some(display(1700., 100., 1200., 800.))
        );
        let small = WindowFrame {
            width: 300.,
            height: 200.,
            ..frame
        };
        assert_eq!(
            restored_window_bounds(small, &displays),
            Some(display(1700., 100., 720., 560.)),
            "a frame below the minimum grows to it"
        );
    }

    #[test]
    fn a_saved_offscreen_frame_falls_back_to_centered() {
        let displays = [display(0., 0., 1512., 982.)];
        let on_a_gone_display = WindowFrame {
            x: 1700.,
            y: 100.,
            width: 1200.,
            height: 800.,
        };
        assert_eq!(restored_window_bounds(on_a_gone_display, &displays), None);
        let title_above_the_screen = WindowFrame {
            x: 100.,
            y: -400.,
            width: 1200.,
            height: 800.,
        };
        assert_eq!(
            restored_window_bounds(title_above_the_screen, &displays),
            None,
            "a window whose title strip can't be reached is not restored"
        );
        assert_eq!(restored_window_bounds(on_a_gone_display, &[]), None);
    }
}
