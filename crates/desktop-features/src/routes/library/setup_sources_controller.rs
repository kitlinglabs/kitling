//! What Setup's sources step asks of the Library session: read a repository or marketplace the
//! way Add from Git does, install a repository in one click, and bring chosen plugins of a
//! marketplace over through the plugin queue (each read, all asked about once, then each
//! installed). Every install is the same one-click install the Library uses; Cancel in the one
//! sheet installs none of them. No install here pushes a notification: how each ended goes back
//! to the source's row, which says it in place, so nothing points away from Setup.

use super::LibrarySessionController;
use super::harness_plugins_queue::PluginQueue;
use super::one_click::{Ended, GitInstall, InstallEnd, git_retry};
use crate::routes::library::add_from_git::source_error_line;
use crate::routes::library::git_sheet_preview::PluginRef;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::sources::{FetchAuthority, FetchControls, GitService};
use domain::upstream::{ProposedSource, UpstreamName};
use gpui::{App, Context, Task, Window};
use runtime::sources::{GitPreview, Marketplace, SourceError};
use std::sync::Arc;

/// What reading a source for Setup found.
pub(crate) enum SetupSourceRead {
    /// A repository Kitling can install in one click.
    Repository(Box<GitPreview>),
    /// A marketplace, whose plugins the person chooses from.
    Marketplace(Arc<Marketplace>),
    /// Why it could not be read or installed, in plain words.
    Failed(String),
}

/// What runs once Setup's installs of one row end: how each ended, in order.
pub(crate) type SetupInstallDone = Box<dyn FnOnce(Vec<InstallEnd>, &mut App)>;

impl LibrarySessionController {
    /// Fetches `source` and previews it: a repository, a marketplace's catalog, or why not.
    pub(crate) fn read_setup_source(
        &self,
        source: ProposedSource,
        authority: FetchAuthority,
        cx: &Context<Self>,
    ) -> Task<SetupSourceRead> {
        let failed = |source: &ProposedSource, error: &SourceError| {
            SetupSourceRead::Failed(source_error_line(source, error, false).0)
        };
        let (Some(library), Some(git)) = (self.library_id(), GitService::get(cx)) else {
            return Task::ready(failed(&source, &SourceError::Unsupported));
        };
        let preview = cx.global::<ApplicationSupervisor>().handle().preview_git(
            &library,
            Arc::clone(&git),
            source.clone(),
            None,
            None,
            FetchControls::new(authority),
            cx,
        );
        cx.spawn(async move |_, cx| match preview.await {
            Ok(preview) => match engine::one_click::installable(&preview.preview) {
                Ok(()) => SetupSourceRead::Repository(Box::new(preview)),
                Err(refusal) => {
                    SetupSourceRead::Failed(domain::trust::visible_text(&refusal.to_string()))
                }
            },
            Err(SourceError::Marketplace) => {
                let read = cx.update(|cx| {
                    Self::read_marketplace(git, source.clone(), authority, Arc::default(), cx)
                });
                match read.await {
                    Ok(marketplace) => SetupSourceRead::Marketplace(Arc::new(marketplace)),
                    Err(error) => failed(&source, &error),
                }
            }
            Err(error) => failed(&source, &error),
        })
    }

    /// Installs a repository Setup previewed, in one click.
    pub(crate) fn install_setup_repository(
        &mut self,
        preview: GitPreview,
        source: &ProposedSource,
        authority: FetchAuthority,
        done: SetupInstallDone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.install_git(
            &GitInstall {
                git: preview,
                request: None,
                plugin: None,
            },
            Some(git_retry(source, None, authority)),
            Ended::inline(move |_, end, _, cx| done(vec![end.clone()], cx)),
            window,
            cx,
        );
    }

    /// Brings `plugins` of `marketplace` over through the plugin queue: each is read, all are
    /// asked about once, then each installs; `done` hears how each ended.
    pub(crate) fn install_setup_plugins(
        &mut self,
        marketplace: &Arc<Marketplace>,
        plugins: Vec<UpstreamName>,
        done: SetupInstallDone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plugins = plugins
            .into_iter()
            .map(|plugin| PluginRef {
                flags: marketplace
                    .catalog
                    .plugin(&plugin)
                    .map(|entry| entry.flags.clone())
                    .unwrap_or_default(),
                marketplace: Arc::clone(marketplace),
                plugin,
            })
            .collect();
        self.begin_plugin_queue(PluginQueue::setup(plugins, done), window, cx);
    }
}
