//! The one-time notice after Kitling removed its copies beside a harness's own plugin:
//! "Kitling removed N copies that duplicated a plugin. M edited copies are kept." with Show
//! (the first kept copy's Resource, where Keep mine and Move to Trash wait) and Dismiss.
//! Read after each Library status update until it shows, never over Setup; closing it in any
//! way records the dismissal, so it never shows again.

use super::desktop_shell::KitlingDesktop;
use desktop_app::navigation::Route;
use desktop_app::supervisor::ApplicationSupervisor;
use domain::identifiers::ResourceId;
use engine::ids::LibraryId;
use engine::read_models::PluginDuplicateCleanup;
use gpui::{Context, IntoElement as _, ParentElement as _, Styled as _, Window, div};
use gpui_component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    notification::Notification,
};

const SHOW: &str = "Show";
const DISMISS: &str = "Dismiss";

struct PluginDuplicateCleanupNotice;

/// The notice's line, or `None` while nothing was removed.
pub(crate) fn plugin_duplicate_cleanup_line(cleanup: &PluginDuplicateCleanup) -> Option<String> {
    let removed = match cleanup.removed {
        0 => return None,
        1 => "Kitling removed 1 copy that duplicated a plugin.".to_owned(),
        count => format!("Kitling removed {count} copies that duplicated a plugin."),
    };
    Some(match cleanup.kept.len() {
        0 => removed,
        1 => format!("{removed} 1 edited copy is kept."),
        count => format!("{removed} {count} edited copies are kept."),
    })
}

impl KitlingDesktop {
    /// Reads the cleanup once per Library status update until its notice shows.
    pub(crate) fn read_plugin_duplicate_cleanup(&mut self, window: &Window, cx: &Context<Self>) {
        if self.route(cx) == Route::Setup || self.plugin_duplicate_cleanup_reading.is_some() {
            return;
        }
        let Some(library) = self.library.read(cx).library_id(cx) else {
            return;
        };
        if self.plugin_duplicate_cleanup_shown.as_ref() == Some(&library) {
            return;
        }
        self.plugin_duplicate_cleanup_reading = Some(library.clone());
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .read_plugin_duplicate_cleanup(&library, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.plugin_duplicate_cleanup_reading = None;
                match result {
                    Ok(Some(cleanup)) => {
                        this.show_plugin_duplicate_cleanup(library, &cleanup, window, cx);
                    }
                    // Dismissed earlier: nothing to read again while this Library is open.
                    Ok(None) => this.plugin_duplicate_cleanup_shown = Some(library),
                    Err(error) => {
                        tracing::warn!(%error, "could not read the plugin duplicate cleanup");
                    }
                }
            });
        })
        .detach();
    }

    fn show_plugin_duplicate_cleanup(
        &mut self,
        library: LibraryId,
        cleanup: &PluginDuplicateCleanup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.route(cx) == Route::Setup {
            return;
        }
        let Some(line) = plugin_duplicate_cleanup_line(cleanup) else {
            return;
        };
        self.plugin_duplicate_cleanup_shown = Some(library.clone());
        window.push_notification(
            plugin_duplicate_cleanup_notice(
                line,
                cleanup.kept.first().cloned(),
                library,
                cx.weak_entity(),
            ),
            cx,
        );
    }
}

fn plugin_duplicate_cleanup_notice(
    line: String,
    kept: Option<ResourceId>,
    library: LibraryId,
    shell: gpui::WeakEntity<KitlingDesktop>,
) -> Notification {
    let dismiss = |cx: &mut Context<Notification>| {
        let toast = cx.entity().downgrade();
        Button::new("plugin-duplicate-cleanup-dismiss")
            .label(DISMISS)
            .on_click(move |_, window, cx| {
                let _ = toast.update(cx, |toast, cx| toast.dismiss(window, cx));
            })
    };
    let notification = Notification::info(line)
        .autohide(false)
        // Show, Dismiss, and the close button all end it for good.
        .on_close(move |_, cx| {
            drop(
                cx.global::<ApplicationSupervisor>()
                    .handle()
                    .dismiss_plugin_duplicate_cleanup(&library, cx),
            );
        });
    let notification = match kept {
        Some(resource_id) => notification
            .content(move |_, _, cx| {
                div()
                    .pt_2()
                    .child(dismiss(cx).ghost().small())
                    .into_any_element()
            })
            .action(move |_, _, cx| {
                let toast = cx.entity().downgrade();
                let shell = shell.clone();
                let resource_id = resource_id.clone();
                Button::new("plugin-duplicate-cleanup-show")
                    .label(SHOW)
                    .on_click(move |_, window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.open_resource(resource_id.clone(), window, cx);
                        });
                        let _ = toast.update(cx, |toast, cx| toast.dismiss(window, cx));
                    })
            }),
        None => notification.action(move |_, _, cx| dismiss(cx)),
    };
    notification.id::<PluginDuplicateCleanupNotice>()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleanup(removed: usize, kept: usize) -> PluginDuplicateCleanup {
        PluginDuplicateCleanup {
            removed,
            kept: (0..kept)
                .map(|index| ResourceId::try_new(format!("resource-{index}")))
                .collect::<Result<_, _>>()
                .unwrap_or_default(),
        }
    }

    #[test]
    fn the_cleanup_notice_counts_what_was_removed_and_kept() {
        assert_eq!(plugin_duplicate_cleanup_line(&cleanup(0, 2)), None);
        assert_eq!(
            plugin_duplicate_cleanup_line(&cleanup(1, 0)).as_deref(),
            Some("Kitling removed 1 copy that duplicated a plugin.")
        );
        assert_eq!(
            plugin_duplicate_cleanup_line(&cleanup(88, 1)).as_deref(),
            Some("Kitling removed 88 copies that duplicated a plugin. 1 edited copy is kept.")
        );
        assert_eq!(
            plugin_duplicate_cleanup_line(&cleanup(88, 2)).as_deref(),
            Some("Kitling removed 88 copies that duplicated a plugin. 2 edited copies are kept.")
        );
    }
}
