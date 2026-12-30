//! Setup's optional sources step as a view: the address field, the rows it and the
//! suggestions make, and a marketplace's plugins to choose from. The Library session does the
//! reading and installing; this view keeps each row's state.

use crate::features::github_connection::{
    self, CHOOSE_ORGANIZATIONS, GITHUB_ICON_PATH, GitHubAction, GitHubLine, ORGANIZATIONS_HEADING,
    Place, code_chip, github_line, perform,
};
use crate::routes::discover::discover_presenters::show_more_page_label;
use crate::routes::discover::install::one_click_install::UndoReplace;
use crate::routes::discover::sources::add_from_git::typed_source;
use crate::routes::discover::sources::setup_sources_controller::{
    SetupInstallDone, SetupSourceRead,
};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::setup::setup_sources::{
    Adding, FIELD_ERROR, FIELD_LABEL, FIELD_PLACEHOLDER, ORGANIZATION_ROWS, PLUGIN_ROWS,
    PRIVATE_NOTE, RowAction, RowGroups, SUGGESTED_HEADING, SUGGESTED_REASON, SourceOrigin,
    SourceRow, SourceState, add_plugins_label, bring_to_top, group_rows, is_busy, preview_count,
    removable, remove_label, row_action, row_status, state_after, suggested_sources,
};
use desktop_app::github_connection::Discovery;
use desktop_app::github_session::{GitHubSession, GitHubState};
use desktop_app::supervisor::sources::FetchAuthority;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, icon_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::status::{Tone, busy_line, status_line};
use domain::trust::visible_text;
use domain::upstream::{ProposedSource, UpstreamName, UpstreamSourceKind};
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, IntoElement, Render, Role, SharedString,
    Subscription, Task, Window, div, prelude::*, px,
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
/// usually), gets their Git sign-in; a suggestion is fetched anonymously, as Discover fetches
/// a directory entry. The GitHub token only finds repositories and is never used to fetch one.
const fn authority(origin: SourceOrigin) -> FetchAuthority {
    match origin {
        SourceOrigin::Typed | SourceOrigin::Organization => FetchAuthority::User,
        SourceOrigin::Suggested => FetchAuthority::Anonymous,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fetch {
    Add,
    Preview,
}

fn input_value(input: Option<&Entity<InputState>>, cx: &App) -> String {
    input.map_or_default(|input| input.read(cx).value().to_string())
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent view flags, not a state machine"
)]
pub(crate) struct SetupSourcesView {
    library: Entity<LibrarySessionController>,
    input: Option<Entity<InputState>>,
    rows: Vec<SourceRow>,
    refused: Option<String>,
    /// The step was just shown, so `to_suggest` is read at the next render.
    arrived: bool,
    /// The suggestions without a row yet: all of them at first, then those that couldn't be read.
    to_suggest: Vec<ProposedSource>,
    github: Entity<GitHubSession>,
    synced: Option<Arc<Discovery>>,
    all_organization_rows: bool,
    watching: bool,
    reads: HashMap<String, Task<()>>,
    subscriptions: Vec<Subscription>,
}

impl SetupSourcesView {
    pub(crate) fn new(library: Entity<LibrarySessionController>, cx: &mut Context<Self>) -> Self {
        // A suggestion or organization row is left out once Kitling has it as a source.
        let sources = library.read(cx).sources().clone();
        let subscriptions = vec![cx.observe(&sources, |_, _, cx| cx.notify())];
        Self {
            library,
            input: None,
            rows: Vec::new(),
            refused: None,
            arrived: true,
            to_suggest: suggested_sources(),
            github: GitHubSession::shared(cx),
            synced: None,
            all_organization_rows: false,
            watching: false,
            reads: HashMap::new(),
            subscriptions,
        }
    }

    fn start_watching(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.watching, true) {
            return;
        }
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

    fn read_shown_organization_rows(&mut self, window: &Window, cx: &mut Context<Self>) {
        let organization = group_rows(&self.rows, &self.existing_sources(cx)).organization;
        for index in self.shown_organization_rows(organization) {
            if matches!(self.rows[index].state, SourceState::Suggested) {
                self.read(index, Fetch::Preview, window, cx);
            }
        }
    }

    fn shown_organization_rows(&self, organization: Vec<usize>) -> Vec<usize> {
        let limit = if self.all_organization_rows {
            organization.len()
        } else {
            ORGANIZATION_ROWS
        };
        organization.into_iter().take(limit).collect()
    }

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

    #[cfg(test)]
    pub(crate) const fn field_error(&self) -> bool {
        self.refused.is_some()
    }

    #[cfg(test)]
    pub(crate) fn names(&self) -> Vec<String> {
        self.rows.iter().map(SourceRow::name).collect()
    }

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

    /// The step is shown again: suggestions that couldn't be read, offline or without git, are
    /// tried once more.
    pub(crate) fn arrive(&mut self, cx: &mut Context<Self>) {
        self.arrived = true;
        cx.notify();
    }

    fn suggest(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.arrived) {
            return;
        }
        let existing = self.existing_sources(cx);
        // Each suggestion is read at once, so its row says what it is (a repository to add,
        // or a marketplace to open) before anyone presses anything.
        for source in std::mem::take(&mut self.to_suggest) {
            let row = SourceRow::new(source, SourceOrigin::Suggested);
            let identity = row.identity();
            if existing.contains(&identity) || self.index_of(&identity).is_some() {
                continue;
            }
            self.rows.push(row);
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
        let Some(source) = typed_source(&typed) else {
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
    /// read is left out until the step is shown again, since nobody asked for it.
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
        let discover = self.library.read(cx).services().discover;
        let read = discover.update(cx, |flow, cx| {
            flow.read_setup_source(source.clone(), authority(origin), cx)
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
                    shown: PLUGIN_ROWS,
                };
            }
            // Nobody asked for a suggestion, so it isn't shown as failed; an organization's
            // repository says why it can't be read, since it is the person's own.
            SetupSourceRead::Failed { .. } if !add && origin == SourceOrigin::Suggested => {
                self.to_suggest.push(self.rows.remove(index).source);
            }
            SetupSourceRead::Failed { message, retryable } => {
                self.rows[index].state = SourceState::Failed { message, retryable };
            }
        }
        cx.notify();
    }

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
        let discover = self.library.read(cx).services().discover;
        discover.update(cx, |flow, cx| {
            flow.install_setup_repository(preview, &source, authority(origin), done, window, cx);
        });
        cx.notify();
    }

    fn index_of(&self, identity: &str) -> Option<usize> {
        self.rows.iter().position(|row| row.identity() == identity)
    }

    fn on_installed(identity: &str, before: SourceState, cx: &Context<Self>) -> SetupInstallDone {
        let view = cx.weak_entity();
        let identity = identity.to_owned();
        Box::new(move |ends, cx| {
            // An install that ends at once does so while this view is still starting it.
            cx.defer(move |cx| {
                let _ = view.update(cx, |this, cx| {
                    let Some(index) = this.index_of(&identity) else {
                        return;
                    };
                    this.rows[index].state = state_after(ends, before);
                    cx.notify();
                });
            });
        })
    }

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
        let install = self.library.read(cx).services().install;
        install.update(cx, |flow, cx| {
            flow.undo_replace(
                replaced,
                Box::new(move |_, result, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let Some(SourceState::Added { undo, replaced, .. }) = this
                            .index_of(&identity)
                            .and_then(|index| this.rows.get_mut(index))
                            .map(|row| &mut row.state)
                        else {
                            return;
                        };
                        *undo = UndoReplace::after(&result);
                        if let Err(left) = result {
                            *replaced = left.replaced;
                        }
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

    fn show_more_plugins(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(SourceState::Marketplace { shown, .. }) =
            self.rows.get_mut(index).map(|row| &mut row.state)
        {
            *shown += PLUGIN_ROWS;
            cx.notify();
        }
    }

    /// How many plugins are ticked and not added yet.
    pub(crate) fn chosen_plugins(&self) -> usize {
        self.rows
            .iter()
            .map(|row| match &row.state {
                SourceState::Marketplace { chosen, .. } => chosen.len(),
                _ => 0,
            })
            .sum()
    }

    /// Adds every ticked plugin, as leaving the step does: a tick is a choice made, with or
    /// without its marketplace's own Add button.
    pub(crate) fn install_every_chosen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for index in 0..self.rows.len() {
            self.install_chosen(index, window, cx);
        }
    }

    fn install_chosen(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        let SourceState::Marketplace {
            marketplace,
            chosen,
            shown,
            ..
        } = &row.state
        else {
            return;
        };
        if chosen.is_empty() {
            return;
        }
        let (marketplace, chosen, shown) = (marketplace.clone(), chosen.clone(), *shown);
        let before = SourceState::Marketplace {
            marketplace: marketplace.clone(),
            chosen: chosen.clone(),
            choosing: false,
            shown,
        };
        row.state = SourceState::Installing(Adding::Plugins(chosen.len()));
        let identity = row.identity();
        let done = Self::on_installed(&identity, before, cx);
        let discover = self.library.read(cx).services().discover;
        discover.update(cx, |flow, cx| {
            flow.install_setup_plugins(&marketplace, chosen, done, window, cx);
        });
        cx.notify();
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one row: its mark, status, action and Remove"
    )]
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
            match (action.map(IntoElement::into_any_element), remove) {
                (Some(action), Some(remove)) => Some(
                    h_flex()
                        .gap_1()
                        .child(action)
                        .child(remove)
                        .into_any_element(),
                ),
                (Some(action), None) => Some(action),
                (None, Some(remove)) => Some(remove),
                (None, None) => None,
            },
            cx,
        );
        let picker = match &row.state {
            SourceState::Marketplace {
                marketplace,
                chosen,
                choosing: true,
                shown,
            } => Some(Self::render_picker(index, marketplace, chosen, *shown, cx)),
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
        shown: usize,
        cx: &Context<Self>,
    ) -> AnyElement {
        let more = marketplace.catalog.plugins.len().saturating_sub(shown);
        let plugins = marketplace
            .catalog
            .plugins
            .iter()
            .take(shown)
            .map(|plugin| {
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
            .when(more > 0, |this| {
                this.child(
                    h_flex().child(
                        app_button(("setup-source-more-plugins", index), ButtonRole::Neutral)
                            .label(show_more_page_label(more, PLUGIN_ROWS))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.show_more_plugins(index, cx);
                            })),
                    ),
                )
            })
            .child(
                h_flex().justify_end().child(
                    app_button(("setup-source-add-plugins", index), ButtonRole::Primary)
                        .label(if chosen.is_empty() {
                            "Add plugins".to_owned()
                        } else {
                            add_plugins_label(chosen.len())
                        })
                        .disabled(chosen.is_empty())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.install_chosen(index, window, cx);
                        })),
                ),
            )
            .into_any_element()
    }
}

fn source_line(
    id: gpui::ElementId,
    mark: AnyElement,
    name: impl Into<SharedString>,
    status: AnyElement,
    action: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let name = name.into();
    super::setup_view::setup_item_row(
        id,
        mark,
        cx.theme().background,
        div()
            .truncate()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .child(name.clone()),
        status,
        action,
        cx,
    )
    .test_support()
    .role(Role::ListItem)
    .aria_label(name)
    .into_any_element()
}

fn group_heading(id: &'static str, title: &'static str, aside: AnyElement) -> AnyElement {
    h_flex()
        .gap_2()
        .items_baseline()
        .child(
            heading(id, title, 2)
                .text_sm()
                .font_weight(FontWeight::MEDIUM),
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
                .child(format!("@{}", visible_text(&found.login)))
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
    #[expect(
        clippy::too_many_lines,
        reason = "the step top to bottom: the field, then each group"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.suggest(window, cx);
        self.start_watching(window, cx);
        let input = self.input(window, cx);
        let RowGroups {
            own,
            organization,
            suggested,
        } = group_rows(&self.rows, &self.existing_sources(cx));
        let organization_count = organization.len();
        let shown = self.shown_organization_rows(organization);
        let hidden = organization_count - shown.len();
        let render_rows = |indices: &[usize]| {
            let mut rows: Vec<AnyElement> = Vec::new();
            for &index in indices {
                if !rows.is_empty() {
                    rows.push(Separator::horizontal().into_any_element());
                }
                rows.push(Self::render_row(index, &self.rows[index], cx));
            }
            rows
        };
        let rows = render_rows(&own);
        let mut organization_rows = render_rows(&shown);
        if hidden > 0 && !organization_rows.is_empty() {
            organization_rows.push(Separator::horizontal().into_any_element());
            organization_rows.push(Self::render_show_more(hidden, cx));
        }
        let suggested = render_rows(&suggested);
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
                            .flex_1()
                            .min_w_0()
                            .max_w(px(560.))
                            .gap_1p5()
                            .child(Input::new(&input).aria_label(FIELD_LABEL))
                            .child(hint),
                    )
                    .child(
                        app_button("setup-source-add", ButtonRole::Neutral)
                            .label("Add")
                            .h(px(32.))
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
