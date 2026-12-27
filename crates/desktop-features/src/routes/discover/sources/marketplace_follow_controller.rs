//! Follow on a marketplace's Discover page. Nothing is installed.

use super::sources_controller::DiscoverFlow;
use crate::routes::discover::discover_picks::MarketplaceFollow;
use desktop_app::supervisor::{ApplicationSupervisor, SupervisorRequestError};
use engine::marketplace_follow::{MarketplaceFollowWrite, marketplace_key};
use gpui::{AppContext as _, Context, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use std::collections::BTreeSet;

pub(crate) const COULDNT_FOLLOW: &str = "Couldn't change following. Try again.";

impl DiscoverFlow {
    pub(crate) fn read_marketplace_follow(&self, cx: &mut Context<Self>) {
        let Some(library) = self.link.library_id(cx) else {
            return;
        };
        let Some(marketplace) = self
            .discover_picks
            .update(cx, |picks, _| picks.begin_follow_read())
        else {
            return;
        };
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return;
        };
        let read = supervisor.handle().followed_marketplaces(&library, cx);
        let kinds: Vec<_> = self
            .sources
            .read(cx)
            .statuses()
            .iter()
            .map(|status| status.source.kind.clone())
            .collect();
        cx.spawn(async move |this, cx| {
            let followed = read.await;
            let _ = this.update(cx, |this, cx| {
                let picks = this.discover_picks.clone();
                let key = marketplace_key(&marketplace.source);
                let followed = match followed {
                    Ok(followed) => followed,
                    Err(error) => {
                        this.follow_read_failed(&key, &error, cx);
                        return;
                    }
                };
                this.follow_retry.reset();
                let entry = followed
                    .iter()
                    .find(|entry| marketplace_key(&entry.catalog) == key);
                let new_plugins: BTreeSet<String> = entry.map_or_default(|entry| {
                    let installed = entry.installed_from(kinds.iter());
                    entry
                        .new_plugins(&installed)
                        .into_iter()
                        .map(str::to_owned)
                        .collect()
                });
                let shown = picks.update(cx, |picks, cx| {
                    picks.set_follow(
                        MarketplaceFollow {
                            key,
                            following: entry.is_some(),
                            new_plugins: new_plugins.clone(),
                            saving: false,
                        },
                        cx,
                    )
                });
                if let Some(entry) = entry
                    && shown
                    && !new_plugins.is_empty()
                {
                    this.record_follow(
                        MarketplaceFollowWrite::Seen {
                            catalog: entry.catalog.clone(),
                            plugins: new_plugins,
                        },
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Asks again after each pause a busy Library gets, then leaves Follow out until the
    /// marketplace is opened again.
    fn follow_read_failed(
        &mut self,
        key: &str,
        error: &SupervisorRequestError,
        cx: &mut Context<Self>,
    ) {
        tracing::warn!(%error, "could not read whether a marketplace is followed");
        let retry_key = key.to_owned();
        let retried = self.follow_retry.schedule(cx, move |this, cx| {
            this.discover_picks
                .update(cx, |picks, _| picks.follow_failed(&retry_key, true));
            this.read_marketplace_follow(cx);
        });
        if !retried {
            self.follow_retry.reset();
            self.discover_picks
                .update(cx, |picks, _| picks.follow_failed(key, false));
        }
    }

    pub(crate) fn toggle_marketplace_follow(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(library) = self.link.library_id(cx) else {
            return;
        };
        let picks = self.discover_picks.clone();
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
        picks.update(cx, |picks, cx| picks.follow_saving(&follow.key, None, cx));
        cx.spawn_in(window, async move |_, cx| {
            let result = saved.await;
            let _ = cx.update(|window, cx| {
                let now = if result.is_ok() {
                    following
                } else {
                    follow.following
                };
                picks.update(cx, |picks, cx| {
                    picks.follow_saving(&follow.key, Some(now), cx);
                });
                if let Err(error) = result {
                    tracing::warn!(%error, "could not change following");
                    window.push_notification(Notification::warning(COULDNT_FOLLOW), cx);
                }
            });
        })
        .detach();
    }

    /// Stops following a marketplace whose plugin sources were just removed, and shows it
    /// unfollowed on its Discover page.
    pub(crate) fn unfollow_removed_marketplace(
        &self,
        catalog: domain::upstream::ProposedSource,
        cx: &mut Context<Self>,
    ) {
        let key = marketplace_key(&catalog);
        self.record_follow(MarketplaceFollowWrite::Unfollow { catalog }, cx);
        self.discover_picks
            .update(cx, |picks, cx| picks.follow_saving(&key, Some(false), cx));
    }

    fn record_follow(&self, write: MarketplaceFollowWrite, cx: &Context<Self>) {
        let Some(library) = self.link.library_id(cx) else {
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
