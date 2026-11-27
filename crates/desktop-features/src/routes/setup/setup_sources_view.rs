//! Setup's optional sources step as a view: the address field, the rows it and the
//! suggestions make, and a marketplace's plugins to choose from. The Library session does the
//! reading and installing; this view keeps each row's state.

use crate::features::github_connection::{
    self, CHOOSE_ORGANIZATIONS, GITHUB_ICON_PATH, GitHubAction, GitHubLine, ORGANIZATIONS_HEADING,
    Place, code_chip, github_line, perform,
};
use crate::features::harness_icons::icon as harness_icon;
use crate::routes::library::harness_plugins::{
    MOVE_INTO_KITLING, QueueSummary, SummaryPlace, move_detail, move_line,
};
use crate::routes::library::install_sheet_presenters::TRY_AGAIN;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::library::library_session_controller::one_click::{UNDO_REPLACE, UndoReplace};
use crate::routes::library::library_session_controller::setup_sources::{
    SetupInstallDone, SetupSourceRead,
};
use crate::routes::setup::setup_sources::{
    Adding, FIELD_ERROR, FIELD_LABEL, FIELD_PLACEHOLDER, ORGANIZATION_ROWS, POPULAR_SUGGESTIONS,
    PRIVATE_NOTE, RowAction, RowGroups, SUGGESTED_HEADING, SUGGESTED_REASON, SourceOrigin,
    SourceRow, SourceState, add_plugins_label, bring_to_top, group_rows, is_busy, popular_sources,
    preview_count, removable, remove_label, row_action, row_status, source_address, state_after,
};
use desktop_app::github_connection::Discovery;
use desktop_app::github_session::{GitHubSession, GitHubState};
use desktop_app::supervisor::sources::FetchAuthority;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, icon_button};
use desktop_ui::primitives::status::{Tone, busy_line, status_line};
use domain::trust::visible_text;
use domain::upstream::{ProposedSource, UpstreamName, UpstreamSourceKind};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, IntoElement, Render, Role,
    SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName,
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    separator::Separator,
    v_flex,
};
use runtime::sources::GitPreview;
use std::collections::HashMap;
use std::sync::Arc;

const SOURCES_PLACE: &str = "Settings → Sources";

/// Who may fetch a row: a source the person typed, or one in their organizations (private,
/// usually), gets their Git sign-in; a directory suggestion is fetched anonymously, as Discover
/// fetches it. The GitHub token only finds repositories and is never used to fetch one.
const fn authority(origin: SourceOrigin) -> FetchAuthority {
    match origin {
        SourceOrigin::Typed | SourceOrigin::Organization => FetchAuthority::User,
        SourceOrigin::Popular => FetchAuthority::Anonymous,
    }
}

/// Why a row is read: to add it, or only to say what a suggestion is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fetch {
    Add,
    Preview,
}

/// What the address field holds.
fn input_value(input: Option<&Entity<InputState>>, cx: &App) -> String {
    input
        .map(|input| input.read(cx).value().to_string())
        .unwrap_or_default()
}

#[allow(clippy::struct_excessive_bools)] // Independent view flags, not a state machine.
pub(crate) struct SetupSourcesView {
    library: Entity<LibrarySessionController>,
    /// Built on first render, which has the window an input needs.
    input: Option<Entity<InputState>>,
    rows: Vec<SourceRow>,
    /// The typed text that could not be read as an address, while the field still holds it.
    refused: Option<String>,
    suggested: bool,
    github: Entity<GitHubSession>,
    /// The search whose repositories are listed, so each is added once.
    synced: Option<Arc<Discovery>>,
    /// Whether every organization repository shows, not only the first few.
    all_organization_rows: bool,
    /// Whether the window-bound subscriptions are in place (made on first render).
    watching: bool,
    /// Reading the directory for suggestions.
    suggesting: Option<Task<()>>,
    /// Each row's read, by identity: starting another drops the one before.
    reads: HashMap<String, Task<()>>,
    /// Whether the Move into Kitling row lists each plugin that couldn't move.
    move_details_open: bool,
    subscriptions: Vec<Subscription>,
}

impl SetupSourcesView {
    pub(crate) fn new(library: Entity<LibrarySessionController>, cx: &mut Context<Self>) -> Self {
        // The Move into Kitling row follows the plugins the harnesses have and the sources
        // Kitling has.
        let (plugins, sources) = {
            let library = library.read(cx);
            (library.harness_plugins().clone(), library.sources().clone())
        };
        let subscriptions = vec![
            cx.observe(&plugins, |_, _, cx| cx.notify()),
            cx.observe(&sources, |_, _, cx| cx.notify()),
        ];
        Self {
            library,
            input: None,
            rows: Vec::new(),
            refused: None,
            suggested: false,
            github: GitHubSession::shared(cx),
            synced: None,
            all_organization_rows: false,
            watching: false,
            suggesting: None,
            reads: HashMap::new(),
            move_details_open: false,
            subscriptions,
        }
    }

    /// On first render: read the harnesses' plugins for the Move into Kitling row (the choices
    /// are saved by now, so each chosen harness counts), follow the GitHub connection, look
    /// through the organizations again (when connected), and look again on coming back from
    /// choosing organizations on GitHub.
    fn start_watching(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.watching, true) {
            return;
        }
        self.library.update(cx, |library, cx| {
            library.read_harness_plugins(None, window, cx);
        });
        let github = self.github.clone();
        self.subscriptions
            .push(cx.observe_in(&github, window, |this, _, window, cx| {
                this.sync_organizations(window, cx);
                cx.notify();
            }));
        self.subscriptions
            .push(github_connection::watch_window(&github, window, cx));
    }

    /// Lists the repositories the last search found, each once, never one Kitling already
    /// has. The first few are read at once so each row says what it is.
    fn sync_organizations(&mut self, window: &Window, cx: &mut Context<Self>) {
        let GitHubState::Connected(found) = self.github.read(cx).state().clone() else {
            return;
        };
        if self
            .synced
            .as_ref()
            .is_some_and(|synced| Arc::ptr_eq(synced, &found))
        {
            return;
        }
        self.synced = Some(found.clone());
        let existing = self.existing_sources(cx);
        for repository in &found.repositories {
            let identity = repository.identity();
            if existing.contains(&identity) || self.index_of(&identity).is_some() {
                continue;
            }
            let Ok(source) = ProposedSource::parse(&repository.address(), None, None) else {
                continue;
            };
            self.rows
                .push(SourceRow::new(source, SourceOrigin::Organization));
        }
        self.read_shown_organization_rows(window, cx);
    }

    /// Reads the organization rows on show that have not been read yet.
    fn read_shown_organization_rows(&mut self, window: &Window, cx: &mut Context<Self>) {
        let shown = self.shown_organization_rows();
        for index in shown {
            if matches!(self.rows[index].state, SourceState::Suggested) {
                self.read(index, Fetch::Preview, window, cx);
            }
        }
    }

    /// The organization rows on show: the first few, or all once asked.
    fn shown_organization_rows(&self) -> Vec<usize> {
        let organization = group_rows(&self.rows).organization;
        let limit = if self.all_organization_rows {
            organization.len()
        } else {
            ORGANIZATION_ROWS
        };
        organization.into_iter().take(limit).collect()
    }

    /// The address field, which takes focus when the step is shown.
    pub(crate) fn input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.input {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(FIELD_PLACEHOLDER));
        self.subscriptions.push(
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                // The field also reports a change when Return is pressed, so the error
                // clears only once the address itself is edited.
                InputEvent::Change => {
                    let value = input_value(this.input.as_ref(), cx);
                    if this
                        .refused
                        .as_ref()
                        .is_some_and(|refused| *refused != value)
                    {
                        this.refused = None;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => this.add_typed(window, cx),
                _ => {}
            }),
        );
        self.input = Some(input.clone());
        input
    }

    /// Whether the field shows its error.
    #[cfg(test)]
    pub(crate) const fn field_error(&self) -> bool {
        self.refused.is_some()
    }

    /// The rows, by name.
    #[cfg(test)]
    pub(crate) fn names(&self) -> Vec<String> {
        self.rows.iter().map(SourceRow::name).collect()
    }

    /// Identities of the repositories already Kitling sources.
    fn existing_sources(&self, cx: &App) -> Vec<String> {
        self.library
            .read(cx)
            .sources()
            .read(cx)
            .statuses()
            .iter()
            .filter_map(|status| match &status.source.kind {
                UpstreamSourceKind::Git { url, .. } => Some(url.identity().to_ascii_lowercase()),
                _ => None,
            })
            .collect()
    }

    /// Fills the suggestions once: the most popular repositories in the Kitling directory,
    /// never one Kitling already has. The directory is the one Discover read off the foreground
    /// when it has; otherwise it is parsed in the background here.
    fn suggest(&mut self, window: &Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.suggested, true) {
            return;
        }
        let directory = self
            .library
            .read(cx)
            .discover_picks()
            .read(cx)
            .directory()
            .to_vec();
        if !directory.is_empty() {
            self.add_suggestions(&directory, window, cx);
            return;
        }
        let read = cx.background_spawn(async { runtime::discovery::bundled_directory() });
        self.suggesting = Some(cx.spawn_in(window, async move |this, cx| {
            let directory = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.add_suggestions(&directory, window, cx);
                cx.notify();
            });
        }));
    }

    /// Adds the most popular repositories in `directory` as suggestions and reads each.
    fn add_suggestions(
        &mut self,
        directory: &[Arc<runtime::discovery::DirectoryEntry>],
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.existing_sources(cx);
        let popular = popular_sources(directory, &existing, POPULAR_SUGGESTIONS);
        // Each suggestion is read at once, so its row says what it is (a repository to add,
        // or a marketplace to open) before anyone presses anything.
        for source in popular {
            self.rows
                .push(SourceRow::new(source, SourceOrigin::Popular));
            self.read(self.rows.len() - 1, Fetch::Preview, window, cx);
        }
    }

    fn add_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.clone() else {
            return;
        };
        let typed = input.read(cx).value().to_string();
        if typed.trim().is_empty() {
            return;
        }
        let Ok(source) = ProposedSource::parse(&source_address(&typed), None, None) else {
            self.refused = Some(typed);
            cx.notify();
            return;
        };
        input.update(cx, |input, cx| input.set_value("", window, cx));
        // Whatever was typed shows right under the field: checked if new, a suggestion, or
        // failed before; otherwise its row moves up as it stands.
        if bring_to_top(&mut self.rows, source) {
            self.read(0, Fetch::Add, window, cx);
        } else if matches!(self.rows[0].state, SourceState::Repository(_)) {
            self.install_repository(0, window, cx);
        } else {
            cx.notify();
        }
    }

    /// Fetches the row at `index`. Asked to add, a repository then installs and a marketplace
    /// opens its plugins; a suggestion's preview only says what it is, and one that cannot be
    /// read is dropped, since nobody asked for it.
    fn read(&mut self, index: usize, fetch: Fetch, window: &Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        row.state = SourceState::Checking {
            add: fetch == Fetch::Add,
        };
        let source = row.source.clone();
        let origin = row.origin;
        let identity = row.identity();
        let read = self.library.update(cx, |library, cx| {
            library.read_setup_source(source.clone(), authority(origin), cx)
        });
        cx.notify();
        let task = cx.spawn_in(window, {
            let identity = identity.clone();
            async move |this, cx| {
                let result = read.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.reads.remove(&identity);
                    this.apply_read(&identity, result, window, cx);
                });
            }
        });
        self.reads.insert(identity, task);
    }

    /// Applies a finished read to the row `identity`, by what the row wants now: typing a
    /// suggestion's address while its preview is read makes it the person's own, to add.
    fn apply_read(
        &mut self,
        identity: &str,
        result: SetupSourceRead,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.index_of(identity) else {
            return;
        };
        let SourceState::Checking { add } = self.rows[index].state else {
            return;
        };
        let origin = self.rows[index].origin;
        match result {
            SetupSourceRead::Repository(preview) => {
                self.rows[index].state = SourceState::Repository(Arc::new(*preview));
                if add {
                    self.install_repository(index, window, cx);
                }
            }
            SetupSourceRead::Marketplace(marketplace) => {
                self.rows[index].state = SourceState::Marketplace {
                    marketplace,
                    chosen: Vec::new(),
                    choosing: add,
                };
            }
            // A directory suggestion nobody asked for is dropped; an organization's
            // repository says why it can't be read, since it is the person's own.
            SetupSourceRead::Failed(_) if !add && origin == SourceOrigin::Popular => {
                self.rows.remove(index);
            }
            SetupSourceRead::Failed(message) => {
                self.rows[index].state = SourceState::Failed(message);
            }
        }
        cx.notify();
    }

    /// Installs the repository previewed in the row at `index`, in one click.
    fn install_repository(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        let SourceState::Repository(preview) = &row.state else {
            return;
        };
        let before = row.state.clone();
        let preview = GitPreview::clone(preview);
        let count = preview_count(&preview);
        let (source, origin, identity) = (row.source.clone(), row.origin, row.identity());
        row.state = SourceState::Installing(Adding::Items(count));
        let done = Self::on_installed(&identity, before, cx);
        self.library.update(cx, |library, cx| {
            library.install_setup_repository(preview, &source, authority(origin), done, window, cx);
        });
        cx.notify();
    }

    fn index_of(&self, identity: &str) -> Option<usize> {
        self.rows.iter().position(|row| row.identity() == identity)
    }

    /// What runs when the installs for the row `identity` end: the row says how, in place
    /// ([`state_after`]); `before` is what Add… goes back to when nothing was added.
    fn on_installed(identity: &str, before: SourceState, cx: &Context<Self>) -> SetupInstallDone {
        let view = cx.weak_entity();
        let identity = identity.to_owned();
        Box::new(move |ends, cx| {
            let _ = view.update(cx, |this, cx| {
                let Some(index) = this.index_of(&identity) else {
                    return;
                };
                this.rows[index].state = state_after(ends, before);
                cx.notify();
            });
        })
    }

    /// Add… on a row that added nothing: back to what it was, then added again, so the
    /// questions are asked again.
    fn add_again(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        let SourceState::NotAdded { before, .. } = &row.state else {
            return;
        };
        row.state = SourceState::clone(before);
        match &row.state {
            SourceState::Repository(_) => self.install_repository(index, window, cx),
            SourceState::Marketplace { .. } => self.install_chosen(index, window, cx),
            _ => cx.notify(),
        }
    }

    /// Remove on a row that failed or added nothing: it leaves the list, and a read of it still
    /// running stops (its task drops).
    pub(crate) fn remove_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self
            .rows
            .get(index)
            .is_some_and(|row| removable(&row.state))
        {
            return;
        }
        let row = self.rows.remove(index);
        self.reads.remove(&row.identity());
        cx.notify();
    }

    /// Undo replace on a row: the person's own skills it replaced go back to their version
    /// (and their updates pause), said in place.
    fn undo_replace(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        let SourceState::Added { replaced, undo, .. } = &mut row.state else {
            return;
        };
        let replaced = replaced.clone();
        *undo = UndoReplace::Undoing;
        let identity = row.identity();
        let view = cx.weak_entity();
        self.library.update(cx, |library, cx| {
            library.undo_replace(
                replaced,
                Box::new(move |_, result, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let Some(SourceState::Added { undo, .. }) = this
                            .index_of(&identity)
                            .and_then(|index| this.rows.get_mut(index))
                            .map(|row| &mut row.state)
                        else {
                            return;
                        };
                        *undo = if result.is_ok() {
                            UndoReplace::Done
                        } else {
                            UndoReplace::Failed
                        };
                        cx.notify();
                    });
                }),
                window,
                cx,
            );
        });
        cx.notify();
    }

    fn toggle_plugin(&mut self, index: usize, plugin: &UpstreamName, cx: &mut Context<Self>) {
        if let Some(SourceState::Marketplace { chosen, .. }) =
            self.rows.get_mut(index).map(|row| &mut row.state)
        {
            if let Some(at) = chosen.iter().position(|name| name == plugin) {
                chosen.remove(at);
            } else {
                chosen.push(plugin.clone());
            }
            cx.notify();
        }
    }

    fn set_choosing(&mut self, index: usize, open: bool, cx: &mut Context<Self>) {
        if let Some(SourceState::Marketplace { choosing, .. }) =
            self.rows.get_mut(index).map(|row| &mut row.state)
        {
            *choosing = open;
            cx.notify();
        }
    }

    fn install_chosen(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        let SourceState::Marketplace {
            marketplace,
            chosen,
            ..
        } = &row.state
        else {
            return;
        };
        if chosen.is_empty() {
            return;
        }
        let (marketplace, chosen) = (marketplace.clone(), chosen.clone());
        let before = SourceState::Marketplace {
            marketplace: marketplace.clone(),
            chosen: chosen.clone(),
            choosing: false,
        };
        row.state = SourceState::Installing(Adding::Plugins(chosen.len()));
        let identity = row.identity();
        let done = Self::on_installed(&identity, before, cx);
        self.library.update(cx, |library, cx| {
            library.install_setup_plugins(&marketplace, chosen, done, window, cx);
        });
        cx.notify();
    }

    /// A row: its mark, name and status, its one action, and (when it failed or added
    /// nothing) Remove.
    #[allow(clippy::too_many_lines)] // One row: its mark, status, action and Remove.
    fn render_row(index: usize, row: &SourceRow, cx: &Context<Self>) -> AnyElement {
        let (status, tone) = row_status(row);
        let icon = tone.icon();
        let name = visible_text(&row.name());
        let action = match (&row.state, row_action(&row.state)) {
            (_, Some(action)) => {
                let (id, accessible) = match action {
                    RowAction::Add => ("setup-source-add", format!("Add {name}")),
                    RowAction::AddAgain => ("setup-source-add-again", format!("Add {name}")),
                    RowAction::TryAgain => ("setup-source-retry", format!("Try {name} again")),
                    RowAction::UndoReplace => (
                        "setup-source-undo-replace",
                        format!("Undo replace from {name}"),
                    ),
                };
                Some(
                    app_button((id, index), ButtonRole::Neutral)
                        .label(action.label())
                        .accessibility_label(accessible)
                        .on_click(cx.listener(move |this, _, window, cx| match action {
                            RowAction::Add => this.install_repository(index, window, cx),
                            RowAction::AddAgain => this.add_again(index, window, cx),
                            RowAction::TryAgain => this.read(index, Fetch::Add, window, cx),
                            RowAction::UndoReplace => this.undo_replace(index, window, cx),
                        })),
                )
            }
            // A marketplace opens and closes in place: the plugins are under its row.
            (SourceState::Marketplace { choosing, .. }, None) => {
                let open = *choosing;
                let label = if open {
                    format!("Hide plugins from {name}")
                } else {
                    format!("Show plugins from {name}")
                };
                let icon = if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                };
                Some(
                    icon_button(("setup-source-toggle", index), label, icon, cx).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.set_choosing(index, !open, cx);
                        }),
                    ),
                )
            }
            _ => None,
        };
        // A failed row, or one that added nothing, can leave the list.
        let remove = removable(&row.state).then(|| {
            icon_button(
                ("setup-source-remove", index),
                remove_label(&name),
                IconName::Close,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.remove_row(index, cx)))
            .into_any_element()
        });
        let mark = Icon::empty()
            .path(GITHUB_ICON_PATH)
            .size_4()
            .text_color(cx.theme().foreground)
            .into_any_element();
        let line = source_line(
            ("setup-source-row", index).into(),
            mark,
            name,
            if is_busy(&row.state) {
                busy_line(("setup-source-status", index), status, cx).into_any_element()
            } else {
                status_line(("setup-source-status", index), status, tone, icon, cx)
                    .into_any_element()
            },
            action
                .map(IntoElement::into_any_element)
                .map(|action| match remove {
                    Some(remove) => h_flex()
                        .gap_1()
                        .child(action)
                        .child(remove)
                        .into_any_element(),
                    None => action,
                }),
            cx,
        );
        let picker = match &row.state {
            SourceState::Marketplace {
                marketplace,
                chosen,
                choosing: true,
            } => Some(Self::render_picker(index, marketplace, chosen, cx)),
            _ => None,
        };
        v_flex()
            .w_full()
            .child(line)
            .children(picker)
            .into_any_element()
    }

    /// A marketplace's plugins to choose from, under its row. None start chosen, so adding a
    /// large marketplace never installs everything in it. The list grows with the page rather
    /// than scrolling on its own, so the page is the one thing that scrolls.
    fn render_picker(
        index: usize,
        marketplace: &runtime::sources::Marketplace,
        chosen: &[UpstreamName],
        cx: &Context<Self>,
    ) -> AnyElement {
        let plugins = marketplace.catalog.plugins.iter().map(|plugin| {
            let name = plugin.name.clone();
            let label = if plugin.display_name.is_empty() {
                plugin.name.to_string()
            } else {
                plugin.display_name.clone()
            };
            v_flex()
                .gap_0p5()
                .child(
                    Checkbox::new(SharedString::from(format!(
                        "setup-plugin-{index}-{}",
                        plugin.name
                    )))
                    .label(visible_text(&label))
                    .checked(chosen.contains(&plugin.name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_plugin(index, &name, cx);
                    })),
                )
                .when(!plugin.description.is_empty(), |this| {
                    this.child(
                        div()
                            .pl_6()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .line_clamp(2)
                            .child(visible_text(&plugin.description)),
                    )
                })
        });
        v_flex()
            .id(("setup-source-plugins", index))
            .px_4()
            .pb_4()
            .gap_3()
            .child(
                v_flex()
                    .id(("setup-source-plugin-list", index))
                    .role(Role::Group)
                    .aria_label("Plugins")
                    .gap_2()
                    .children(plugins),
            )
            .child(
                h_flex().justify_end().child(
                    app_button(("setup-source-add-plugins", index), ButtonRole::Primary)
                        .label(add_plugins_label(chosen.len()))
                        .disabled(chosen.is_empty())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.install_chosen(index, window, cx);
                        })),
                ),
            )
            .into_any_element()
    }
}

/// Asks Setup to open the picker that moves the harnesses' plugins into Kitling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MovePlugins;

impl EventEmitter<MovePlugins> for SetupSourcesView {}

impl SetupSourcesView {
    /// Try again on the Move into Kitling row: moves only the plugins that failed, in place.
    /// What the move replaced and was not undone stays offered for Undo replace.
    fn move_retry(summary: &QueueSummary, undo: UndoReplace, cx: &Context<Self>) -> AnyElement {
        let retried = summary.clone();
        app_button("setup-move-retry", ButtonRole::Neutral)
            .label(TRY_AGAIN)
            .accessibility_label(summary.retry_label())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.move_details_open = false;
                this.library.update(cx, |library, cx| {
                    library.retry_plugin_queue(&retried, undo, SummaryPlace::InPlace, window, cx);
                });
            }))
            .into_any_element()
    }

    /// Undo replace on the Move into Kitling row: the person's own the move replaced go back.
    fn move_undo(cx: &Context<Self>) -> AnyElement {
        app_button("setup-move-undo-replace", ButtonRole::Neutral)
            .label(UNDO_REPLACE)
            .on_click(cx.listener(|this, _, window, cx| {
                this.library.update(cx, |library, cx| {
                    library.undo_queue_replace(window, cx);
                });
            }))
            .into_any_element()
    }

    /// The plugins a harness installed that the person's other harnesses could have: the first
    /// row, since they are where this person's plugins already come from. None when there are
    /// none to move and no move to report. Once a move ends the row says how it went, in place
    /// ("Moved 12 of 19 · 7 couldn't move"), with Show details for each failure and why and
    /// each plugin that moved, and
    /// Try again for only the ones that failed. A move that replaced some of the person's own
    /// offers Undo replace: as the row's action, or beside Show details when Try again is it.
    fn render_move(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let library = self.library.read(cx);
        let plugins = library.harness_plugins().read(cx);
        let offers = plugins.move_offers(library.sources().read(cx).statuses());
        let summary = plugins.summary().cloned();
        let undo = plugins.undo();
        let progress = plugins.progress().map(str::to_owned);
        let line = match (&progress, &summary) {
            (Some(progress), _) => progress.clone(),
            (None, Some(summary)) => summary.line_after(undo),
            (None, None) => move_line(&offers)?,
        };
        let undoable = summary
            .as_ref()
            .is_some_and(|summary| summary.undoable(undo));
        let mark = offers
            .first()
            .and_then(|offer| offer.has.first())
            .map_or_else(
                || {
                    Icon::empty()
                        .path(crate::features::resource_components::HARNESS_ICON_PATH)
                        .size_4()
                        .into_any_element()
                },
                |harness| harness_icon(*harness, cx.theme().mode.is_dark()),
            );
        let failed = summary
            .as_ref()
            .filter(|summary| !summary.failed.is_empty());
        let open = self.move_details_open;
        let detail = match failed {
            Some(_) => h_flex()
                .gap_2()
                .child(
                    app_button("setup-move-details", ButtonRole::Neutral)
                        .label(if open { "Hide details" } else { "Show details" })
                        .aria_expanded(open)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.move_details_open = !open;
                            cx.notify();
                        })),
                )
                .when(undoable, |this| this.child(Self::move_undo(cx)))
                .into_any_element(),
            None => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .when(!offers.is_empty(), |this| {
                    this.child(move_detail(offers.len()))
                })
                .into_any_element(),
        };
        let action = match failed {
            Some(summary) => Some(Self::move_retry(summary, undo, cx)),
            None if undoable => Some(Self::move_undo(cx)),
            None if progress.is_some() => None,
            None => (!offers.is_empty()).then(|| {
                app_button("setup-move-plugins", ButtonRole::Neutral)
                    .label(MOVE_INTO_KITLING)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(MovePlugins)))
                    .into_any_element()
            }),
        };
        let row = source_line(
            "setup-move-plugins-row".into(),
            mark,
            line,
            detail,
            action,
            cx,
        );
        let failures = failed
            .filter(|_| open)
            .map(|summary| Self::move_failures(summary, cx));
        Some(
            v_flex()
                .w_full()
                .child(row)
                .children(failures)
                .into_any_element(),
        )
    }

    /// What a finished move couldn't move, and why, then what it moved: under the move row
    /// while Show details is open.
    fn move_failures(summary: &QueueSummary, cx: &Context<Self>) -> impl IntoElement {
        let line = |id: &'static str, index: usize, text: String| {
            let text = SharedString::from(text);
            div()
                .id((id, index))
                .test_support()
                .role(Role::Label)
                .aria_label(text.clone())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        let moved = summary.moved_lines();
        v_flex()
            .px_4()
            .pb_4()
            .gap_2()
            .child(
                v_flex()
                    .id("setup-move-failures")
                    .test_support()
                    .role(Role::Group)
                    .aria_label("Couldn't move")
                    .gap_2()
                    .children(
                        summary
                            .failure_lines()
                            .into_iter()
                            .enumerate()
                            .map(|(index, failure)| line("setup-move-failure", index, failure)),
                    ),
            )
            .when(!moved.is_empty(), |this| {
                this.child(
                    v_flex()
                        .id("setup-move-moved-list")
                        .test_support()
                        .role(Role::Group)
                        .aria_label("Moved")
                        .gap_2()
                        .children(
                            moved
                                .into_iter()
                                .enumerate()
                                .map(|(index, moved)| line("setup-move-moved", index, moved)),
                        ),
                )
            })
    }
}

/// One row, named by its line: the mark in its tile, the name over its status, then its one
/// action.
fn source_line(
    id: gpui::ElementId,
    mark: AnyElement,
    name: impl Into<SharedString>,
    status: AnyElement,
    action: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let name = name.into();
    h_flex()
        .id(id)
        .test_support()
        .role(Role::ListItem)
        .aria_label(name.clone())
        .w_full()
        .gap_3()
        .px_4()
        .py_3()
        .items_center()
        .child(
            div()
                .size(px(36.))
                .flex_none()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .flex()
                .items_center()
                .justify_center()
                .child(mark),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(name),
                )
                .child(status),
        )
        .children(action)
        .into_any_element()
}

/// A group's heading with a muted aside beside it.
fn group_heading(id: &'static str, heading: &'static str, aside: AnyElement) -> AnyElement {
    h_flex()
        .gap_2()
        .items_baseline()
        .child(
            div()
                .id(id)
                .role(Role::Heading)
                .aria_level(2)
                .aria_label(heading)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(heading),
        )
        .child(aside)
        .into_any_element()
}

impl SetupSourcesView {
    /// The GitHub section: once plugins were found, they show under "From your organizations"
    /// with who is signed in and Choose organizations; otherwise one row says where the
    /// connection stands and offers its next step. Nothing shows in a build without a GitHub
    /// App.
    fn render_github(
        &self,
        organization_rows: Vec<AnyElement>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let github = self.github.read(cx);
        let state = github.state();
        // Found repositories stay on screen while a search runs again, so the list never
        // jumps under the person; the row takes over only once nothing was found.
        let listed = match (state, &self.synced) {
            (GitHubState::Connected(found), _) | (GitHubState::Searching { .. }, Some(found)) => {
                Some(found.clone())
            }
            _ => None,
        };
        if let (Some(found), false) = (listed, organization_rows.is_empty()) {
            let session = self.github.clone();
            let aside = h_flex()
                .gap_1()
                .items_baseline()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("@{} ·", visible_text(&found.login)))
                .child(
                    app_button("setup-choose-organizations", ButtonRole::Neutral)
                        .label(CHOOSE_ORGANIZATIONS)
                        .on_click(move |_, _, cx| {
                            perform(GitHubAction::ChooseOrganizations, &session, cx);
                        }),
                )
                .into_any_element();
            return Some(
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(group_heading(
                        "setup-organizations-heading",
                        ORGANIZATIONS_HEADING,
                        aside,
                    ))
                    .child(source_card(
                        "setup-organization-rows",
                        ORGANIZATIONS_HEADING,
                        organization_rows,
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        let line = github_line(state, Place::Setup, organization_rows.len())?;
        Some(source_card(
            "setup-github-row",
            "Your GitHub organizations",
            vec![github_row(&line, &self.github, cx)],
            cx,
        ))
    }

    /// "Show N more" under the first few organization repositories.
    fn render_show_more(hidden: usize, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .px_4()
            .py_2()
            .child(
                app_button("setup-organizations-more", ButtonRole::Neutral)
                    .label(format!("Show {hidden} more"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.all_organization_rows = true;
                        this.read_shown_organization_rows(window, cx);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

/// The GitHub row: its mark, title and status, the code while it shows, and its action (with
/// Cancel beside Copy and open GitHub).
fn github_row(line: &GitHubLine, session: &Entity<GitHubSession>, cx: &App) -> AnyElement {
    let mark = Icon::empty()
        .path(GITHUB_ICON_PATH)
        .size_4()
        .text_color(cx.theme().foreground)
        .into_any_element();
    let icon = line.tone.icon();
    let status = v_flex()
        .gap_2()
        .child(if line.busy {
            busy_line("setup-github-status", line.status.clone(), cx).into_any_element()
        } else {
            status_line(
                "setup-github-status",
                line.status.clone(),
                line.tone,
                icon,
                cx,
            )
            .into_any_element()
        })
        .when_some(line.code.as_deref(), |this, code| {
            this.child(code_chip(code, cx))
        })
        .into_any_element();
    let actions = h_flex()
        .gap_2()
        .children(github_connection::action_buttons(
            line,
            session,
            ["setup-github-cancel", "setup-github-action"],
        ))
        .into_any_element();
    source_line(
        "setup-github".into(),
        mark,
        visible_text(&line.title),
        status,
        Some(actions),
        cx,
    )
}

/// A list of rows in one rounded card.
fn source_card(
    id: &'static str,
    label: &'static str,
    rows: Vec<AnyElement>,
    cx: &App,
) -> AnyElement {
    v_flex()
        .id(id)
        .role(Role::List)
        .aria_label(label)
        .w_full()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .children(rows)
        .into_any_element()
}

impl Render for SetupSourcesView {
    #[allow(clippy::too_many_lines)] // The step top to bottom: the field, then each group.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.suggest(window, cx);
        self.start_watching(window, cx);
        let input = self.input(window, cx);
        let RowGroups {
            own,
            organization,
            suggested,
        } = group_rows(&self.rows);
        let shown = self.shown_organization_rows();
        let hidden = organization.len() - shown.len();
        let render_rows = |first: Option<AnyElement>, indices: &[usize]| {
            let mut rows: Vec<AnyElement> = first.into_iter().collect();
            for &index in indices {
                if !rows.is_empty() {
                    rows.push(Separator::horizontal().into_any_element());
                }
                rows.push(Self::render_row(index, &self.rows[index], cx));
            }
            rows
        };
        let rows = render_rows(self.render_move(cx), &own);
        let mut organization_rows = render_rows(None, &shown);
        if hidden > 0 && !organization_rows.is_empty() {
            organization_rows.push(Separator::horizontal().into_any_element());
            organization_rows.push(Self::render_show_more(hidden, cx));
        }
        let suggested = render_rows(None, &suggested);
        let github = self.render_github(organization_rows, cx);
        let hint = if self.refused.is_some() {
            status_line(
                "setup-source-field-error",
                FIELD_ERROR,
                Tone::Error,
                IconName::TriangleAlert,
                cx,
            )
            .into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(PRIVATE_NOTE)
                .into_any_element()
        };
        v_flex()
            .id("setup-sources")
            .w_full()
            .gap_4()
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(
                        v_flex()
                            .w(px(560.))
                            .gap_1p5()
                            .child(Input::new(&input).aria_label(FIELD_LABEL))
                            .child(hint),
                    )
                    .child(
                        app_button("setup-source-add", ButtonRole::Neutral)
                            .label("Add")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_typed(window, cx)),
                            ),
                    ),
            )
            .when(!rows.is_empty(), |this| {
                this.child(source_card("setup-source-rows", "Your sources", rows, cx))
            })
            .children(github)
            // Directory picks sit in their own group under a heading, so they read as offers,
            // not as sources the person already has.
            .when(!suggested.is_empty(), |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(group_heading(
                            "setup-suggested-heading",
                            SUGGESTED_HEADING,
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(SUGGESTED_REASON)
                                .into_any_element(),
                        ))
                        .child(source_card(
                            "setup-suggested-rows",
                            "Suggested sources",
                            suggested,
                            cx,
                        )),
                )
            })
            .child(super::setup_view::setup_note(
                "setup-sources-note",
                IconName::Info,
                "",
                SOURCES_PLACE,
                cx,
            ))
    }
}

#[cfg(test)]
#[path = "setup_sources_view_tests.rs"]
mod tests;
