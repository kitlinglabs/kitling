//! Loads the Discover page's Kitling picks (design spec S7a) and installs a pick or plugin in one
//! click. The catalog is read offline first (saved or bundled), then
//! refreshed from the Kitling host; both run off the foreground, and a failed refresh keeps the
//! picks shown.
//!
//! Search (S7b) is local: the Library's own marketplace catalogs are read from the git cache for
//! it, and Install on a repository result fetches the repository anonymously and installs it (or
//! opens Discover scoped to it, for a marketplace).

use super::LibrarySessionController;
use crate::routes::discover::discover_picks::{DiscoverPicks, ResultFetch};
use crate::routes::discover::discover_view::RepositoryInstall;
use crate::routes::library::add_from_git::{Recovery, source_error_line};

use crate::routes::library::git_sheet_preview::{Discovered, PluginRef};
use desktop_app::catalog::CatalogService;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::sources::{FetchAuthority, FetchControls, GitService};
use domain::catalog::CatalogEntry;
use domain::upstream::UpstreamSourceKind;
use gpui::{AppContext as _, Context, Entity, WeakEntity, Window};
use runtime::sources::SourceError;
use std::sync::Arc;
use std::time::Duration;

/// How long work runs before its spinner shows (design spec States).
const SPINNER_DELAY: Duration = Duration::from_millis(300);

/// Why Install on a Discover card failed when no Library is open.
pub(crate) const NO_LIBRARY_TO_INSTALL: &str = "Choose a Library first";

/// How a repository discovery found is fetched: never with the user's credentials (sources
/// plan, Decisions → Access), with the app's own wait and fetch limits.
pub(crate) const DISCOVERED_FETCH: FetchAuthority = FetchAuthority::Anonymous;

impl LibrarySessionController {
    /// The Discover page's state.
    pub(crate) const fn discover_picks(&self) -> &Entity<DiscoverPicks> {
        &self.discover_picks
    }

    /// Shows `picks`'s spinner (through `show`) once its work has run for 300 ms.
    fn spinner_after_delay(
        picks: WeakEntity<DiscoverPicks>,
        show: fn(&mut DiscoverPicks, &mut Context<DiscoverPicks>),
        cx: &Context<Self>,
    ) {
        let delay = cx.background_executor().timer(SPINNER_DELAY);
        cx.spawn(async move |_, cx| {
            delay.await;
            let _ = picks.update(cx, show);
        })
        .detach();
    }

    /// Discover is shown: the first time, reads the picks offline and then refreshes them
    /// (only when automatic checks are on; Retry always refreshes); every time, reads which
    /// picks the Library already has.
    pub(crate) fn show_discover(&self, automatic: bool, cx: &mut Context<Self>) {
        if let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() {
            let harnesses = supervisor.active_harnesses(cx);
            self.discover_picks
                .update(cx, |picks, cx| picks.set_harnesses(harnesses, cx));
        }
        let Some(service) = CatalogService::get(cx) else {
            // Nothing could ever read the picks: say so, with Retry, instead of loading forever.
            self.discover_picks.update(cx, |picks, cx| {
                if !picks.loaded() {
                    tracing::warn!("no catalog service: the Kitling picks cannot be read");
                    picks.first_load_failed(cx);
                }
            });
            return;
        };
        if !self
            .discover_picks
            .update(cx, |picks, _| picks.begin_first_load())
        {
            return;
        }
        // Held weakly: a read still pending when its window closes must not keep the page alive.
        let picks = self.discover_picks.downgrade();
        let data_root = self.data_root.clone();
        // The bundled directory is parsed off the foreground too, and arrives with the catalog.
        let read = cx.background_spawn(async move {
            (
                runtime::discovery::bundled_directory(),
                service.current(data_root.as_deref()),
            )
        });
        cx.spawn(async move |this, cx| {
            let (directory, catalog) = read.await;
            let shown = picks.update(cx, |picks, cx| {
                picks.receive_directory(directory, cx);
                picks.receive_catalog(catalog, cx);
            });
            if shown.is_err() {
                return;
            }
            if automatic {
                let _ = this.update(cx, |this, cx| this.refresh_picks(cx));
            }
        })
        .detach();
    }

    /// Fetches newer picks from the Kitling host (Retry, and after the first offline read when
    /// automatic checks are on). The spinner shows only after 300 ms.
    pub(crate) fn read_instructions(
        &self,
        key: String,
        entry: Arc<runtime::discovery::DirectoryEntry>,
        cx: &Context<Self>,
    ) {
        let picks = self.discover_picks.downgrade();
        let service = CatalogService::get(cx);
        let read = cx.background_spawn(async move {
            let service = service?;
            match runtime::discovery::read_instructions(&entry, service.transport())? {
                Ok(read) => Some(read),
                Err(error) => {
                    tracing::info!(%error, "could not read a skill's instructions");
                    None
                }
            }
        });
        cx.spawn(async move |_, cx| {
            let read = read.await;
            let _ = picks.update(cx, |picks, cx| picks.receive_instructions(&key, read, cx));
        })
        .detach();
    }

    /// Before any catalog was read (the first read failed), Retry reads the picks again instead.
    pub(crate) fn refresh_picks(&self, cx: &mut Context<Self>) {
        if !self.discover_picks.read(cx).loaded() {
            self.show_discover(true, cx);
            return;
        }
        let Some(service) = CatalogService::get(cx) else {
            return;
        };
        if !self.discover_picks.update(cx, DiscoverPicks::begin_refresh) {
            return;
        }
        // Held weakly: a refresh still pending when its window closes must not keep the page
        // alive.
        let picks = self.discover_picks.downgrade();
        let data_root = self.data_root.clone();
        let refresh = cx.background_spawn(async move { service.refresh(data_root.as_deref()) });
        Self::spinner_after_delay(picks.clone(), DiscoverPicks::show_refresh_spinner, cx);
        cx.spawn(async move |_, cx| {
            let result = refresh.await;
            let _ = picks.update(cx, |picks, cx| picks.receive_refresh(result, cx));
        })
        .detach();
    }

    /// Reads the catalogs of the Library's own marketplace sources from the git cache, once a
    /// search starts, so their other plugins are found offline and after a restart. Nothing is
    /// fetched; a catalog the cache does not hold (a plugin from another repository, or a cache
    /// collected since) is left out.
    pub(crate) fn read_followed_marketplaces(&self, cx: &mut Context<Self>) {
        if !self.discover_picks.read(cx).searching() {
            return;
        }
        let is_marketplace = |status: &engine::upstream::UpstreamSourceStatus| {
            matches!(status.source.kind, UpstreamSourceKind::Marketplace { .. })
        };
        if !self.sources.read(cx).statuses().iter().any(is_marketplace) {
            return;
        }
        let Some(git) = GitService::get(cx) else {
            return;
        };
        if !self
            .discover_picks
            .update(cx, |picks, _| picks.begin_followed_read())
        {
            return;
        }
        let followed: Vec<(UpstreamSourceKind, domain::upstream::UpstreamPin)> = self
            .sources
            .read(cx)
            .statuses()
            .iter()
            .filter(|status| is_marketplace(status))
            .map(|status| (status.source.kind.clone(), status.source.pin.clone()))
            .collect();
        let started = self.session.begin_operation();
        let read = cx.background_spawn(async move {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let mut marketplaces: Vec<Arc<runtime::sources::Marketplace>> = Vec::new();
            for (kind, pin) in &followed {
                match runtime::sources::read_followed_marketplace(
                    &git,
                    kind,
                    pin,
                    FetchAuthority::User.caller(&cancel),
                ) {
                    Ok(marketplace)
                        if !marketplaces.iter().any(|seen| {
                            seen.source.url.identity() == marketplace.source.url.identity()
                        }) =>
                    {
                        marketplaces.push(Arc::new(marketplace));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::info!(%error, "a followed marketplace is not in the git cache");
                    }
                }
            }
            marketplaces
        });
        cx.spawn(async move |this, cx| {
            let marketplaces = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.session.same_library(started) {
                    this.discover_picks
                        .update(cx, |picks, cx| picks.receive_followed(marketplaces, cx));
                }
            });
        })
        .detach();
    }

    /// Install (or Open, or Retry) on a repository result: its repository is fetched anonymously,
    /// as `DISCOVERED_FETCH`, and installed in one click while Install shows busy; a marketplace
    /// opens Discover scoped to it. No sheet opens. A failed fetch shows on the result's detail
    /// with one recovery. A fetch that lands after the window switched Library is dropped.
    pub(crate) fn install_discovered_repository(
        &self,
        install: &RepositoryInstall,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let key = install.key.clone();
        let Some(fetch) = self
            .discover_picks
            .update(cx, |picks, cx| picks.begin_install(&key, cx))
        else {
            return;
        };
        // Nothing can be installed until a Library is open: say so, rather than a fetch error.
        if self.library_id().is_none() {
            self.discover_picks.update(cx, |picks, cx| {
                picks.install_failed(
                    &fetch,
                    NO_LIBRARY_TO_INSTALL.to_owned(),
                    Some(Recovery::ChooseLibrary),
                    cx,
                );
            });
            // And go straight on to choosing one, as File > Choose Library does; the card keeps
            // Choose Library for a picker that was cancelled.
            cx.defer(|cx| cx.dispatch_action(&crate::actions::ChooseLibrary));
            return;
        }
        let source = install.source.clone();
        let discovered = Discovered {
            flags: install.flags.clone(),
        };
        let started = self.session.begin_operation();
        let git = GitService::get(cx);
        let read = match (self.library_id(), git.clone()) {
            (Some(library), Some(git)) => {
                cx.global::<ApplicationSupervisor>().handle().preview_git(
                    &library,
                    git,
                    source.clone(),
                    self.install_project_id(cx),
                    FetchControls::new(DISCOVERED_FETCH).cancelled_by(fetch.flag()),
                    cx,
                )
            }
            _ => gpui::Task::ready(Err(SourceError::Unsupported)),
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Only the fetch Install waits on answers: the page left this result (a search,
                // another marketplace, a switch) or a newer fetch replaced it.
                if !this.session.same_library(started)
                    || !this.discover_picks.read(cx).is_installing(&fetch)
                {
                    return;
                }
                let error = match result {
                    Ok(preview) => match engine::one_click::installable(&preview.preview) {
                        Ok(()) => {
                            this.install_discovered_preview(&fetch, preview, window, cx);
                            return;
                        }
                        Err(refusal) => {
                            SourceError::Library(domain::trust::remote_text(&refusal.to_string()))
                        }
                    },
                    // A marketplace: read its catalog, anonymously too, and browse it here.
                    Err(SourceError::Marketplace) => {
                        if let Some(git) = git {
                            this.open_discovered_marketplace(
                                git, fetch, source, discovered, window, cx,
                            );
                            return;
                        }
                        SourceError::Unsupported
                    }
                    Err(error) => error,
                };
                this.fail_discovered_install(&fetch, &source, &error, cx);
            });
        })
        .detach();
    }

    /// `fetch` landed: `preview` installs in one click, and Install stays busy until it ends.
    pub(crate) fn install_discovered_preview(
        &mut self,
        fetch: &ResultFetch,
        preview: runtime::sources::GitPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fetch = fetch.clone();
        self.install_git(
            &super::one_click::GitInstall {
                git: preview,
                request: None,
                plugin: None,
            },
            None,
            super::one_click::Ended::notify(move |this, _, _, cx| {
                this.discover_picks
                    .update(cx, |picks, cx| picks.install_ended(&fetch, cx));
            }),
            window,
            cx,
        );
    }

    /// Reads the marketplace a repository result turned out to be, anonymously, and opens Discover
    /// scoped to it, the result's flags in its header. Its plugins are fetched anonymously too
    /// ([`runtime::sources::Marketplace::anonymous`]).
    fn open_discovered_marketplace(
        &self,
        git: Arc<runtime::git::sources::GitSources>,
        fetch: ResultFetch,
        source: domain::upstream::ProposedSource,
        discovered: Discovered,
        window: &Window,
        cx: &Context<Self>,
    ) {
        let started = self.session.begin_operation();
        let read = Self::read_marketplace(git, source.clone(), DISCOVERED_FETCH, fetch.flag(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.session.same_library(started)
                    || !this.discover_picks.read(cx).is_installing(&fetch)
                {
                    return;
                }
                match result {
                    Ok(marketplace) => {
                        this.discover_picks
                            .update(cx, |picks, cx| picks.install_ended(&fetch, cx));
                        this.show_marketplace(marketplace, discovered.flags, window, cx);
                    }
                    Err(error) => this.fail_discovered_install(&fetch, &source, &error, cx),
                }
            });
        })
        .detach();
    }

    /// Shows why `fetch` failed, in plain words, with its one recovery.
    fn fail_discovered_install(
        &self,
        fetch: &ResultFetch,
        source: &domain::upstream::ProposedSource,
        error: &SourceError,
        cx: &mut Context<Self>,
    ) {
        tracing::info!(%error, "could not fetch a repository discovery found");
        let (message, recovery) = source_error_line(source, error, false);
        self.discover_picks.update(cx, |picks, cx| {
            picks.install_failed(fetch, message, recovery, cx);
        });
        self.collect_git_cache(cx);
    }

    /// Install on a pick: downloaded, checked against its reviewed digest, and installed in one
    /// click while its Install shows busy.
    pub(crate) fn open_pick_install(
        &mut self,
        entry: CatalogEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = crate::routes::discover::discover_picks::pick_install_key(entry.id.as_str());
        let Some(fetch) = self
            .discover_picks
            .update(cx, |picks, cx| picks.begin_install(&key, cx))
        else {
            return;
        };
        let again = entry.clone();
        self.install_pick(
            entry,
            Some(std::rc::Rc::new(move |this, window, cx| {
                this.open_pick_install(again.clone(), window, cx);
            })),
            super::one_click::Ended::notify(move |this, _, _, cx| {
                this.discover_picks
                    .update(cx, |picks, cx| picks.install_ended(&fetch, cx));
            }),
            window,
            cx,
        );
    }

    /// Install on a plugin of a marketplace browsed in Discover: fetched from where its catalog
    /// entry says and installed in one click while its Install shows busy.
    pub(crate) fn open_plugin_install(
        &mut self,
        plugin: PluginRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key =
            crate::routes::discover::discover_picks::plugin_install_key(plugin.plugin.as_str());
        let Some(fetch) = self
            .discover_picks
            .update(cx, |picks, cx| picks.begin_install(&key, cx))
        else {
            return;
        };
        let again = plugin.clone();
        self.install_plugin(
            plugin,
            Some(std::rc::Rc::new(move |this, window, cx| {
                this.open_plugin_install(again.clone(), window, cx);
            })),
            super::one_click::Ended::notify(move |this, _, _, cx| {
                this.discover_picks
                    .update(cx, |picks, cx| picks.install_ended(&fetch, cx));
            }),
            window,
            cx,
        );
    }
}

#[cfg(test)]
#[path = "discover_controller_tests.rs"]
mod tests;
