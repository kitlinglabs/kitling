//! What Setup's sources step asks of the Library session: read a repository or marketplace the
//! way Add from Git does, install a repository in one click, and bring chosen plugins of a
//! marketplace over through the plugin queue (each read, all asked about once, then each
//! installed). Every install is the same one-click install the Library uses; Cancel in the one
//! sheet installs none of them. No install here pushes a notification: how each ended goes back
//! to the source's row, which says it in place, so nothing points away from Setup.

use super::sources_controller::DiscoverFlow;
use crate::routes::discover::install::harness_plugins_controller::PluginQueue;
use crate::routes::discover::install::one_click_install::{
    Ended, GitInstall, InstallEnd, git_retry,
};
use crate::routes::discover::sources::add_from_git::{
    Recovery, library_not_open, source_error_line,
};
use crate::routes::discover::sources::git_sheet_preview::PluginRef;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::sources::{FetchAuthority, FetchControls, GitService};
use domain::upstream::{ProposedSource, UpstreamName};
use gpui::{App, Context, Task, Window};
use runtime::sources::{GitPreview, Marketplace, SourceError};
use std::sync::Arc;

pub(crate) enum SetupSourceRead {
    Repository(Box<GitPreview>),
    Marketplace(Arc<Marketplace>),
    Failed { message: String, retryable: bool },
}

pub(crate) type SetupInstallDone = Box<dyn FnOnce(Vec<InstallEnd>, &mut App)>;

impl DiscoverFlow {
    pub(crate) fn read_setup_source(
        &self,
        source: ProposedSource,
        authority: FetchAuthority,
        cx: &Context<Self>,
    ) -> Task<SetupSourceRead> {
        let failed = |source: &ProposedSource, error: &SourceError| {
            let (message, recovery) = source_error_line(source, error, false);
            SetupSourceRead::Failed {
                message,
                retryable: recovery == Some(Recovery::Retry),
            }
        };
        let Some(git) = GitService::get(cx) else {
            return Task::ready(failed(
                &source,
                &SourceError::Git(runtime::git::GitError::Missing),
            ));
        };
        let Some(library) = self.link.library_id(cx) else {
            return Task::ready(failed(&source, &library_not_open()));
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
                Err(refusal) => SetupSourceRead::Failed {
                    message: domain::trust::visible_text(&refusal.to_string()),
                    retryable: false,
                },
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

    pub(crate) fn install_setup_repository(
        &self,
        preview: GitPreview,
        source: &ProposedSource,
        authority: FetchAuthority,
        done: SetupInstallDone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.install.update(cx, |install, cx| {
            install.install_git(
                &GitInstall {
                    git: preview,
                    request: None,
                    plugin: None,
                },
                Some(git_retry(cx.weak_entity(), source, None, authority)),
                Ended::inline(move |_, end, _, cx| done(vec![end.clone()], cx)),
                window,
                cx,
            );
        });
    }

    pub(crate) fn install_setup_plugins(
        &self,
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
                    .map_or_default(|entry| entry.flags.clone()),
                marketplace: Arc::clone(marketplace),
                plugin,
            })
            .collect();
        self.install.update(cx, |install, cx| {
            install.begin_plugin_queue(PluginQueue::setup(plugins, done), window, cx);
        });
    }
}
