//! Follow on a marketplace's Discover page: reads
//! whether the marketplace shown is followed and which of its plugins are new, records them as
//! seen, and follows or unfollows it. Nothing is installed.

use super::LibrarySessionController;
use crate::routes::discover::discover_picks::{DiscoverPicks, MarketplaceFollow};
use desktop_app::supervisor::ApplicationSupervisor;
use engine::marketplace_follow::{MarketplaceFollowWrite, marketplace_key};
use gpui::{AppContext as _, Context, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use std::collections::BTreeSet;

/// What a failed Follow or Unfollow says.
pub(crate) const COULDNT_FOLLOW: &str = "Couldn't change following. Try again.";

impl LibrarySessionController {
    /// Reads the follow state of the marketplace Discover shows, once per marketplace shown,
    /// and records its new plugins as seen (the page keeps marking them New while it is open).
    pub(crate) fn read_marketplace_follow(&self, cx: &mut Context<Self>) {
        let Some(library) = self.library_id() else {
            return;
        };
        let Some(marketplace) = self
            .discover_picks()
            .update(cx, |picks, _| picks.begin_follow_read())
        else {
            return;
        };
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return;
        };
        let read = supervisor.handle().followed_marketplaces(&library, cx);
        let kinds: Vec<_> = self
            .sources()
            .read(cx)
            .statuses()
            .iter()
            .map(|status| status.source.kind.clone())
            .collect();
        cx.spawn(async move |this, cx| {
            let followed = read.await;
            let _ = this.update(cx, |this, cx| {
                let picks = this.discover_picks().clone();
                let Ok(followed) = followed else {
                    picks.update(cx, DiscoverPicks::forget_follow);
                    return;
                };
                let key = marketplace_key(&marketplace.source);
                let entry = followed
                    .iter()
                    .find(|entry| marketplace_key(&entry.catalog) == key);
                let new_plugins: BTreeSet<String> = entry
                    .map(|entry| {
                        let installed = entry.installed_from(kinds.iter());
                        entry
                            .new_plugins(&installed)
                            .into_iter()
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(entry) = entry
                    && !new_plugins.is_empty()
                {
                    this.record_follow(
                        MarketplaceFollowWrite::Seen {
                            catalog: entry.catalog.clone(),
                            plugins: new_plugins.clone(),
                        },
                        cx,
                    );
                }
                picks.update(cx, |picks, cx| {
                    picks.set_follow(
                        MarketplaceFollow {
                            key,
                            following: entry.is_some(),
                            new_plugins,
                            saving: false,
                        },
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    /// Follows the marketplace Discover shows, counting its plugins as seen, or unfollows it.
    pub(crate) fn toggle_marketplace_follow(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(library) = self.library_id() else {
            return;
        };
        let picks = self.discover_picks().clone();
        let (Some(marketplace), Some(follow)) = (
            picks.read(cx).marketplace().cloned(),
            picks.read(cx).follow().cloned(),
        ) else {
            return;
        };
        if follow.saving {
            return;
        }
        let following = !follow.following;
        let write = if following {
            MarketplaceFollowWrite::Follow {
                catalog: marketplace.source.clone(),
                at_ms: chrono::Utc::now().timestamp_millis(),
                read: Some((
                    marketplace.commit.clone(),
                    marketplace
                        .catalog
                        .plugins
                        .iter()
                        .map(|plugin| plugin.name.as_str().to_owned())
                        .collect(),
                )),
            }
        } else {
            MarketplaceFollowWrite::Unfollow {
                catalog: marketplace.source.clone(),
            }
        };
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return;
        };
        let saved = supervisor
            .handle()
            .record_marketplace_follow(&library, write, cx);
        picks.update(cx, |picks, cx| picks.follow_saving(None, cx));
        cx.spawn_in(window, async move |_, cx| {
            let result = saved.await;
            let _ = cx.update(|window, cx| {
                let now = if result.is_ok() {
                    following
                } else {
                    follow.following
                };
                picks.update(cx, |picks, cx| picks.follow_saving(Some(now), cx));
                if let Err(error) = result {
                    tracing::warn!(%error, "could not change following");
                    window.push_notification(Notification::warning(COULDNT_FOLLOW), cx);
                }
            });
        })
        .detach();
    }

    /// Records `write` off the foreground; a failure is only logged (seen plugins are offered
    /// again, which is harmless).
    fn record_follow(&self, write: MarketplaceFollowWrite, cx: &Context<Self>) {
        let Some(library) = self.library_id() else {
            return;
        };
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return;
        };
        let saved = supervisor
            .handle()
            .record_marketplace_follow(&library, write, cx);
        cx.background_spawn(async move {
            if let Err(error) = saved.await {
                tracing::info!(%error, "could not record seen plugins");
            }
        })
        .detach();
    }
}
