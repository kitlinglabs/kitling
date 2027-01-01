//! Settings → Sources: the "Update automatically" switch and the list of git sources.
//!
//! With the switch off, sources are still checked daily and an update waits for Update on its
//! skill. Kitling picks are not listed. A row's one fix sits on it, never in its menu.

use crate::actions::AddFromGit;
use crate::features::github_connection::{
    self, CHOOSE_ORGANIZATIONS, DISCONNECT, DISCONNECT_AND_REVOKE, DISCONNECT_DETAIL,
    DISCONNECT_TITLE, GITHUB_ICON_PATH, GitHubAction, Place, code_chip, github_line, perform,
};
use crate::features::menu::{more_actions_button, view_item};
use crate::features::retry::{load_failed, refresh_failed};
use crate::features::settings_layout::settings_group;
use crate::presenters::join_names;
use crate::routes::discover::install::harness_plugins::HarnessPlugins;
use crate::routes::discover::sources::add_from_git::ADD_TITLE;
use crate::routes::discover::sources::source_presenters::{
    CHECK_NOW, OPENING_MARKETPLACE, PAUSE_UPDATES, RESUME_UPDATES, SourceAction, SourceLine,
    UPDATING, checked_ago, list_name, source_line,
};
use crate::routes::discover::sources::source_presenters::{CHECKING, COULDNT_CHECK};
use crate::routes::discover::sources::sources_controller::DiscoverFlow;
use crate::routes::discover::sources::sources_state::{
    SourceActionFailure, SourcesLoad, SourcesState, listed_in_settings,
};
use crate::routes::library::library_projection::kind_index;
use crate::routes::library::library_route::SourceFilter;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resources::resource_route::ResourceRoute;
use crate::routes::settings::settings_view::settings_error;
use desktop_app::github_session::{GitHubSession, GitHubState};
use desktop_app::preference_writer::{
    PreferenceError, PreferenceWriter, current_update_automatically, set_update_automatically,
};
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, disclosure_button, quiet_open_button,
};
use desktop_ui::primitives::feedback::busy_indicator;
use desktop_ui::primitives::setting_row::SettingRow;
use desktop_ui::primitives::status::{Tone, muted_line, plain_status_line};
use domain::resource::ResourceKind;
use domain::trust::visible_text;
use engine::upstream::UpstreamSourceStatus;
use gpui::{
    App, Context, Entity, IntoElement, ParentElement as _, Render, Role, SharedString, Styled as _,
    Subscription, WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    Disableable as _, Icon, IconName, Sizable as _,
    menu::{DropdownMenu as _, PopupMenuItem},
    skeleton::Skeleton,
    spinner::Spinner,
    switch::Switch,
    tooltip::Tooltip,
    v_flex,
};

pub(crate) const UPDATE_AUTOMATICALLY: &str = "Update automatically";
pub(crate) const UPDATE_AUTOMATICALLY_DETAIL: &str =
    "New versions apply on their own. A skill you edited, and new skills, wait for you.";
pub(crate) const NO_SOURCES: &str = "No sources yet";
pub(crate) const COULDNT_READ: &str = "Couldn't read sources";
pub(crate) const LOADING_SOURCES: &str = "Loading sources";
pub(crate) const REMOVE: &str = "Remove";
pub(crate) const STOP_MEMBER_DETAIL: &str = "Only this skill stops updating.";
const KEPT_AS_YOURS: &str = "Kept as yours";

pub(crate) fn kept_line(count: usize) -> String {
    format!("{count} kept as yours")
}

/// Under a plugin Kitling brought in from a harness: the parts it does not bring, which stay
/// with the harness, "Won't come across: hooks, MCP servers".
pub(crate) fn wont_come_across(parts: &[engine::marketplace::NotImported]) -> String {
    let words = parts
        .iter()
        .copied()
        .map(crate::routes::discover::discover_presenters::part_word)
        .collect::<Vec<_>>();
    format!("Won't come across: {}", words.join(", "))
}

pub(crate) fn source_row_description(status: &str, identity: &str) -> String {
    format!("{status}. {identity}")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SettingsRowText {
    pub(crate) title: String,
    pub(crate) detail: Option<String>,
    pub(crate) name: String,
}

pub(crate) fn settings_row_text(line: &SourceLine) -> SettingsRowText {
    let up_to_date = line.mark == "✓ ";
    let detail = if up_to_date {
        line.detail
            .strip_prefix(line.status.as_str())
            .and_then(|rest| rest.strip_prefix(" (")?.strip_suffix(')'))
            .map(str::to_owned)
            .filter(|rest| !rest.is_empty())
    } else {
        Some(line.detail.clone())
    };
    SettingsRowText {
        title: if up_to_date {
            line.name.clone()
        } else {
            line.title.clone()
        },
        detail,
        name: format!("{}, {}", line.name, line.status),
    }
}

const ROW_TEXT_INSET: f32 = 26.;

pub(crate) fn remove_title(name: &str) -> String {
    format!("Remove {}?", visible_text(name))
}

/// Remove on a marketplace: "Remove acme/team-plugins and its 3 plugins?".
pub(crate) fn remove_marketplace_title(name: &str, plugins: usize) -> String {
    let plugins = if plugins == 1 {
        "its plugin".to_owned()
    } else {
        format!("its {plugins} plugins")
    };
    format!("Remove {} and {plugins}?", visible_text(name))
}

pub(crate) fn stop_member_title(name: &str) -> String {
    format!("Stop updates to {}?", visible_text(name))
}

/// Said when the Library no longer holds anything the source brought.
pub(crate) const REMOVE_DETAIL: &str = "Its resources stay, without updates.";

pub(crate) fn members_line(kinds: impl IntoIterator<Item = ResourceKind>) -> Option<String> {
    let parts = kind_counts(kinds);
    match parts.as_slice() {
        [] => None,
        // One member alone still reads as a count on a row: "1 skill".
        [(_, only)] if parts.iter().map(|(count, _)| count).sum::<usize>() == 1 => {
            Some(format!("1 {only}"))
        }
        _ => Some(
            parts
                .into_iter()
                .map(|(_, part)| part)
                .collect::<Vec<_>>()
                .join(", "),
        ),
    }
}

pub(crate) fn members_line_label(name: &str, line: &str) -> String {
    format!("Show {line} from {} in the Library", visible_text(name))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemovableMember {
    pub(crate) name: String,
    pub(crate) kind: ResourceKind,
    pub(crate) edited: bool,
}

const LISTED_MEMBERS: usize = 8;

pub(crate) fn remove_members_detail(members: &[RemovableMember]) -> String {
    let parts = kind_counts(members.iter().map(|member| member.kind));
    let things = match parts.as_slice() {
        [(1, only)] if members.len() == 1 => format!("1 {only}"),
        [] => "nothing".to_owned(),
        parts => kinds_in_words(parts),
    };
    let mut names = members
        .iter()
        .take(LISTED_MEMBERS)
        .map(|member| {
            let name = visible_text(&member.name);
            if member.edited {
                format!("{name} (you edited it)")
            } else {
                name
            }
        })
        .collect::<Vec<_>>();
    let more = members.len().saturating_sub(LISTED_MEMBERS);
    if more > 0 {
        names.push(format!("{more} more"));
    }
    let listed = join_names(&names);
    format!("It brought {things} into your Library and every harness: {listed}.")
}

/// Says that skills under the source's names stay, since something else brought them.
pub(crate) fn same_named_detail(names: &[String]) -> String {
    let mut listed = names
        .iter()
        .take(LISTED_MEMBERS)
        .map(|name| visible_text(name))
        .collect::<Vec<_>>();
    let more = names.len().saturating_sub(LISTED_MEMBERS);
    if more > 0 {
        listed.push(format!("{more} more"));
    }
    let listed = join_names(&listed);
    if names.len() == 1 {
        format!(
            "You also have a skill with the name of one of its skills that it doesn’t update: \
             {listed}. Removing the source leaves it."
        )
    } else {
        format!(
            "You also have {} skills with the names of its skills that it doesn’t update: \
             {listed}. Removing the source leaves them.",
            names.len()
        )
    }
}

pub(crate) fn delete_same_named_label(members: usize, same_named: usize) -> String {
    format!("Delete all {} everywhere", members + same_named)
}

pub(crate) const fn keep_members_label(count: usize) -> &'static str {
    if count == 1 {
        "Keep it, stop updates"
    } else {
        "Keep them, stop updates"
    }
}

pub(crate) fn delete_members_label(count: usize) -> String {
    if count == 1 {
        "Delete it everywhere".to_owned()
    } else {
        format!("Delete {count} everywhere")
    }
}

/// "2 skills and 1 agent", from [`kind_counts`].
fn kinds_in_words(parts: &[(usize, String)]) -> String {
    let words: Vec<&str> = parts.iter().map(|(_, part)| part.as_str()).collect();
    join_names(&words)
}

fn kind_counts(kinds: impl IntoIterator<Item = ResourceKind>) -> Vec<(usize, String)> {
    let mut counts = [0_usize; 4];
    for kind in kinds {
        counts[kind_index(kind)] += 1;
    }
    let total: usize = counts.iter().sum();
    let nouns = [
        ("skill", "skills"),
        ("agent", "agents"),
        ("command", "commands"),
        ("instruction", "instructions"),
    ];
    counts
        .iter()
        .zip(nouns)
        .filter(|(count, _)| **count > 0)
        .map(|(&count, (one, many))| {
            let part = match (total, count) {
                (1, _) => one.to_owned(),
                (_, 1) => format!("1 {one}"),
                (_, count) => format!("{count} {many}"),
            };
            (count, part)
        })
        .collect()
}

pub(crate) fn row_fix(line: &SourceLine) -> Option<SourceAction> {
    line.action.filter(|action| {
        action.opens_marketplace()
            || matches!(action, SourceAction::Update | SourceAction::TryAgain)
    })
}

/// What a row's spinner says to `VoiceOver` while its fix runs: "Opening marketplace". The
/// button keeps its label, so the row never changes width.
pub(crate) const fn row_fix_busy_label(action: SourceAction) -> &'static str {
    match action {
        SourceAction::OpenMarketplace | SourceAction::SeeCurrentPlugins => OPENING_MARKETPLACE,
        SourceAction::Update => UPDATING,
        action => action.label(),
    }
}

/// A row's menu: Check now, Pause or Resume updates, and Remove. A row's fix is never here.
pub(crate) const fn source_menu_items(paused: bool) -> [&'static str; 3] {
    [
        CHECK_NOW,
        if paused {
            RESUME_UPDATES
        } else {
            PAUSE_UPDATES
        },
        REMOVE,
    ]
}

pub(crate) const fn action_failed_line(action: SourceActionFailure) -> &'static str {
    match action {
        SourceActionFailure::StopUpdates => "Couldn't stop updates",
        SourceActionFailure::Remove => "Couldn't remove",
        SourceActionFailure::Pause => "Couldn't pause updates",
        SourceActionFailure::Resume => "Couldn't resume updates",
        SourceActionFailure::OpenMarketplace => "Couldn't open the marketplace",
        SourceActionFailure::ChangeFolder => "Couldn't change the folder",
        SourceActionFailure::Update => "Couldn't update. Nothing changed.",
        SourceActionFailure::AddNewMembers => "Couldn't add the new skills. Nothing changed.",
        SourceActionFailure::SkipNewMembers => "Couldn't skip the new skills",
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SourcesEvent {
    ShowMembers(SourceFilter),
}

pub(crate) struct SourcesSettingsView {
    library: Entity<LibrarySessionController>,
    discover: Entity<DiscoverFlow>,
    resource_route: WeakEntity<ResourceRoute>,
    sources: Entity<SourcesState>,
    plugins: Entity<HarnessPlugins>,
    github: Entity<GitHubSession>,
    kept_open: Vec<domain::identifiers::UpstreamSourceId>,
    watching: bool,
    /// Update automatically, and why it isn't stored.
    automatic: (bool, Option<PreferenceError>),
    subscriptions: Vec<Subscription>,
}

impl gpui::EventEmitter<SourcesEvent> for SourcesSettingsView {}

impl SourcesSettingsView {
    pub(crate) fn new(
        library: Entity<LibrarySessionController>,
        resource_route: WeakEntity<ResourceRoute>,
        cx: &mut Context<Self>,
    ) -> Self {
        let services = library.read(cx).services();
        let sources = services.sources;
        let discover = services.discover;
        let plugins = services.install.read(cx).harness_plugins().clone();
        let requests = library.read(cx).requests().clone();
        let github = GitHubSession::shared(cx);
        let pending_state = library
            .read(cx)
            .library_route()
            .read(cx)
            .pending_state()
            .clone();
        let observe = vec![
            cx.observe(&sources, |_, _, cx| cx.notify()),
            cx.observe(&plugins, |_, _, cx| cx.notify()),
            // Suggested sources are listed until answered.
            cx.observe(&requests, |_, _, cx| cx.notify()),
            cx.observe(&github, |_, _, cx| cx.notify()),
            // A Delete in flight leaves its members' sources from the click.
            cx.observe(&pending_state, |_, _, cx| cx.notify()),
            cx.observe_global::<PreferenceWriter>(|this, cx| {
                let saved = current_update_automatically(cx);
                if this.automatic != saved {
                    this.automatic = saved;
                    cx.notify();
                }
            }),
        ];
        Self {
            library,
            discover,
            resource_route,
            sources,
            plugins,
            github,
            kept_open: Vec::new(),
            watching: false,
            automatic: current_update_automatically(cx),
            subscriptions: observe,
        }
    }

    fn watch_github(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.watching, true) {
            return;
        }
        self.subscriptions
            .push(github_connection::watch_window(&self.github, window, cx));
    }

    fn github_row(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let state = self.github.read(cx).state();
        let line = github_line(state, Place::Settings, 0)?;
        let connected = matches!(state, GitHubState::Connected(_));
        let session = self.github.clone();
        let trailing = gpui_component::h_flex()
            .gap_2()
            .items_center()
            .when(line.busy, |this| {
                this.child(busy_indicator(
                    "github-row-busy",
                    line.status.clone(),
                    Spinner::new().xsmall(),
                ))
            })
            .when_some(line.code.as_deref(), |this, code| {
                this.child(code_chip(code, cx))
            })
            .children(github_connection::action_buttons(
                &line,
                &session,
                ["settings-github-cancel", "settings-github-action"],
            ))
            .when(connected, |this| this.child(github_menu(&session, cx)));
        Some(
            SettingRow::new("settings-github", line.title.clone())
                .leading(Icon::empty().path(GITHUB_ICON_PATH).small())
                .described(line.status)
                .field(trailing)
                .into_any_element(),
        )
    }

    fn source_menu(
        &self,
        index: usize,
        status: &engine::upstream::UpstreamSourceStatus,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let paused = status.paused();
        let [check_now, pause_or_resume, remove_label] = source_menu_items(paused);
        let source_id = status.source.id.clone();
        let discover = self.discover.downgrade();
        let resource_route = self.resource_route.clone();
        more_actions_button(
            ("source-menu", index),
            format!("Actions for {}", list_name(&status.source.kind)),
            cx,
        )
        .tooltip("Source actions")
        .dropdown_menu(move |menu, _, _| {
            let check_id = source_id.clone();
            let pause_id = source_id.clone();
            let remove_id = source_id.clone();
            let resource_route = resource_route.clone();
            menu.item(view_item(&discover, check_now, move |flow, _, cx| {
                flow.check_sources(Some(check_id.clone()), cx);
            }))
            .item(view_item(&discover, pause_or_resume, move |flow, _, cx| {
                flow.set_source_paused(pause_id.clone(), !paused, cx);
            }))
            .item(view_item(
                &discover,
                remove_label,
                move |flow, window, cx| {
                    let resource_route = resource_route.clone();
                    flow.confirm_remove_source(
                        &remove_id,
                        move |members, window, cx| {
                            let _ = resource_route.update(cx, |route, cx| {
                                route.request_source_deletion(members, None, window, cx);
                            });
                        },
                        window,
                        cx,
                    );
                },
            ))
        })
    }

    fn fix_button(
        &self,
        index: usize,
        status: &engine::upstream::UpstreamSourceStatus,
        fix: SourceAction,
        busy: bool,
    ) -> impl IntoElement {
        let source_id = status.source.id.clone();
        let discover = self.discover.clone();
        let name = list_name(&status.source.kind);
        app_button(("source-row-fix", index), ButtonRole::Neutral)
            .label(fix.label())
            .accessibility_label(if fix == SourceAction::SeeCurrentPlugins {
                format!("{}, {}", visible_text(&name), fix.label())
            } else {
                format!("{} {}", fix.label(), visible_text(&name))
            })
            // A check and an update show their own spinner on the row; Open marketplace shows
            // it here.
            .loading(busy && fix.opens_marketplace())
            .disabled(busy)
            .on_click(move |_, window, cx| {
                discover.update(cx, |flow, cx| match fix {
                    fix if fix.opens_marketplace() => {
                        flow.open_source_marketplace(&source_id, window, cx);
                    }
                    SourceAction::Update => flow.update_source(&source_id, cx),
                    _ => flow.check_sources(Some(source_id.clone()), cx),
                });
            })
    }

    fn new_members_buttons(
        &self,
        index: usize,
        status: &engine::upstream::UpstreamSourceStatus,
        line_status: &str,
        busy: bool,
    ) -> gpui::AnyElement {
        use crate::routes::discover::sources::source_presenters::new_members_action_label;
        let button = |action: SourceAction, role: ButtonRole, position: usize| {
            let source_id = status.source.id.clone();
            let discover = self.discover.clone();
            app_button(("source-row-new", index * 2 + position), role)
                .label(action.label())
                .accessibility_label(new_members_action_label(action, line_status))
                .disabled(busy)
                .on_click(move |_, _, cx| {
                    discover.update(cx, |flow, cx| {
                        if action == SourceAction::AddNewMembers {
                            flow.add_new_members(&source_id, cx);
                        } else {
                            flow.skip_new_members(&source_id, cx);
                        }
                    });
                })
        };
        gpui_component::h_flex()
            .gap_2()
            .child(button(SourceAction::SkipNewMembers, ButtonRole::Neutral, 1))
            .child(button(SourceAction::AddNewMembers, ButtonRole::Primary, 0))
            .into_any_element()
    }

    /// What the plugin `status` follows, brought in from a harness, left out, under its row:
    /// "2 kept as yours" with Show details naming each, and "Won't come across: hooks, MCP
    /// servers". Nothing for any other source, or one that left nothing out.
    fn plugin_lines(
        &self,
        index: usize,
        status: &engine::upstream::UpstreamSourceStatus,
        cx: &Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let Some(source) = self.plugins.read(cx).source(&status.source.id) else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        if !source.kept.is_empty() {
            let open = self.kept_open.contains(&status.source.id);
            let toggled = status.source.id.clone();
            let names = v_flex()
                .id(("source-row-kept-names", index))
                .test_support()
                .role(Role::List)
                .aria_label(KEPT_AS_YOURS)
                .gap_1()
                .pl(px(ROW_TEXT_INSET))
                .children(source.kept.iter().enumerate().map(|(name_index, name)| {
                    let name = visible_text(name);
                    muted_line(
                        ("source-row-kept-name", index * 1000 + name_index),
                        name,
                        cx,
                    )
                    .role(Role::ListItem)
                }));
            lines.push(
                gpui_component::collapsible::Collapsible::new()
                    .open(open)
                    .gap(px(4.))
                    .child(
                        // Pulled out by the button's padding, so its chevron lines up with the
                        // row's text.
                        gpui_component::h_flex().pl(px(ROW_TEXT_INSET)).child(
                            disclosure_button(
                                ("source-row-kept-details", index),
                                kept_line(source.kept.len()),
                                open,
                                cx,
                            )
                            .ml_neg_2p5()
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    if let Some(at) =
                                        view.kept_open.iter().position(|id| *id == toggled)
                                    {
                                        view.kept_open.remove(at);
                                    } else {
                                        view.kept_open.push(toggled.clone());
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                    )
                    .content(names)
                    .into_any_element(),
            );
        }
        if !source.not_imported.is_empty() {
            lines.push(
                muted_line(
                    ("source-row-not-imported", index),
                    wont_come_across(&source.not_imported),
                    cx,
                )
                .pl(px(ROW_TEXT_INSET))
                .into_any_element(),
            );
        }
        lines
    }

    fn members_link(
        index: usize,
        status: &engine::upstream::UpstreamSourceStatus,
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let line = members_line(status.members.iter().filter_map(|member| member.kind))?;
        let name = list_name(&status.source.kind);
        let filter = SourceFilter {
            source_id: status.source.id.clone(),
            name: name.clone(),
        };
        Some(
            gpui_component::h_flex()
                .pl(px(ROW_TEXT_INSET))
                .child(
                    quiet_open_button(("source-row-members", index), line.clone(), cx)
                        .ml_neg_2()
                        .accessibility_label(members_line_label(&name, &line))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(SourcesEvent::ShowMembers(filter.clone()));
                        })),
                )
                .into_any_element(),
        )
    }

    fn rows(&self, cx: &Context<Self>) -> Vec<gpui::AnyElement> {
        let sources = self.sources.read(cx);
        let now = crate::features::relative_time::now_ms(cx);
        // A Delete in flight shows from the click: its members leave their sources' counts, and
        // a source whose last member goes leaves with it.
        let shown = self.shown_sources(cx);
        shown
            .iter()
            .filter(|status| listed_in_settings(status))
            .enumerate()
            .map(|(index, status)| {
                let line = source_line(&status.source.kind, &sources.condition_of(status), now);
                let checking = sources.shows_checking(&status.source.id);
                let opening = sources.is_opening_marketplace(&status.source.id);
                let updating = sources.is_updating(&status.source.id);
                let text = settings_row_text(&line);
                let identity: SharedString = visible_text(&status.identity).into();
                let menu = self.source_menu(index, status, cx);
                let fix = row_fix(&line);
                let busy = if opening || (updating && fix == Some(SourceAction::Update)) {
                    fix.map(row_fix_busy_label)
                } else {
                    checking.then_some(CHECKING)
                };
                let fix = fix.map(|fix| {
                    self.fix_button(index, status, fix, opening || checking || updating)
                });
                let new_members = (line.action == Some(SourceAction::AddNewMembers)).then(|| {
                    self.new_members_buttons(index, status, &line.status, updating || checking)
                });
                let failed = sources.action_failed_for(&status.source.id);
                let plugin_lines = self.plugin_lines(index, status, cx);
                let members_link = Self::members_link(index, status, cx);
                v_flex()
                    .id(("source-row-group", index))
                    .tooltip(move |window, cx| Tooltip::new(identity.clone()).build(window, cx))
                    .child(
                        SettingRow::new(("source-row", index), text.title)
                            .leading(Icon::new(IconName::Globe).small())
                            .when_some(text.detail, |row, detail| {
                                row.description(SharedString::from(detail))
                            })
                            .field(
                                gpui_component::h_flex()
                                    .gap_2()
                                    .when_some(busy, |this, busy| {
                                        this.child(busy_indicator(
                                            ("source-row-busy", index),
                                            busy,
                                            Spinner::new().xsmall(),
                                        ))
                                    })
                                    .children(fix)
                                    .children(new_members)
                                    .child(menu),
                            )
                            // Named without the title's mark (✓, ⚑, ‖), with the status it
                            // stands for, so the status is read with the row.
                            .accessibility_label(text.name)
                            // The full address reaches VoiceOver too, not only the tooltip.
                            .accessibility_description(source_row_description(
                                &line.detail,
                                &visible_text(&status.identity),
                            )),
                    )
                    .children(members_link)
                    .children(plugin_lines)
                    .when_some(failed, |this, failed| {
                        let text = action_failed_line(failed);
                        this.child(
                            plain_status_line(
                                ("source-row-failed", index),
                                text,
                                Tone::Neutral,
                                cx,
                            )
                            .text_sm()
                            // Lines up with the row's title, past its small icon and gap.
                            .pl(px(ROW_TEXT_INSET)),
                        )
                    })
                    .into_any_element()
            })
            .collect()
    }
}

fn add_from_git_button() -> gpui::AnyElement {
    app_button("sources-add-from-git", ButtonRole::Neutral)
        .label(ADD_TITLE)
        .on_click(|_, window, cx| {
            window.dispatch_action(Box::new(AddFromGit), cx);
        })
        .into_any_element()
}

fn github_menu(
    session: &Entity<GitHubSession>,
    cx: &Context<SourcesSettingsView>,
) -> impl IntoElement {
    let session = session.clone();
    more_actions_button("settings-github-menu", "Actions for GitHub", cx)
        .tooltip("GitHub actions")
        .dropdown_menu(move |menu, _, _| {
            let choose = session.clone();
            let disconnect = session.clone();
            menu.item(
                PopupMenuItem::new(CHOOSE_ORGANIZATIONS).on_click(move |_, _, cx| {
                    perform(GitHubAction::ChooseOrganizations, &choose, cx);
                }),
            )
            .item(
                PopupMenuItem::new(DISCONNECT).on_click(move |_, window, cx| {
                    confirm_disconnect(&disconnect, window, cx);
                }),
            )
        })
}

fn confirm_disconnect(session: &Entity<GitHubSession>, window: &mut Window, cx: &mut gpui::App) {
    let answer = window.prompt(
        gpui::PromptLevel::Warning,
        DISCONNECT_TITLE,
        Some(DISCONNECT_DETAIL),
        &[
            gpui::PromptButton::cancel("Cancel"),
            gpui::PromptButton::ok(DISCONNECT),
            gpui::PromptButton::new(DISCONNECT_AND_REVOKE),
        ],
        cx,
    );
    let session = session.clone();
    window
        .spawn(cx, async move |cx| {
            let choice = answer.await;
            if !matches!(choice, Ok(1 | 2)) {
                return;
            }
            session.update(cx, |session, cx| {
                session.disconnect(cx);
                if choice == Ok(2) {
                    session.open_authorized_apps();
                }
            });
        })
        .detach();
}

impl SourcesSettingsView {
    fn load_failed(&self) -> gpui::AnyElement {
        let library = self.library.clone();
        load_failed(
            "sources-failed",
            COULDNT_READ,
            "sources-retry",
            move |_, _, cx| {
                library
                    .read(cx)
                    .discover()
                    .clone()
                    .update(cx, DiscoverFlow::retry_sources);
            },
        )
        .into_any_element()
    }

    fn read_failed(&self) -> gpui::AnyElement {
        let discover = self.discover.clone();
        refresh_failed(
            "sources-failed",
            COULDNT_READ,
            "sources-retry",
            move |_, _, cx| {
                discover.update(cx, DiscoverFlow::retry_sources);
            },
        )
        .into_any_element()
    }

    fn check_failed(&self) -> gpui::AnyElement {
        let discover = self.discover.clone();
        refresh_failed(
            "sources-check-failed",
            COULDNT_CHECK,
            "sources-check-retry",
            move |_, _, cx| {
                discover.update(cx, |flow, cx| flow.check_sources(None, cx));
            },
        )
        .into_any_element()
    }
}

impl SourcesSettingsView {
    fn shown_sources<'a>(&self, cx: &'a App) -> std::borrow::Cow<'a, [UpstreamSourceStatus]> {
        crate::routes::library::pending_projection::project_sources(
            self.sources.read(cx).statuses(),
            self.library
                .read(cx)
                .library_route()
                .read(cx)
                .pending_changes(),
        )
    }

    /// "Checked 5m ago": when a check last reached any listed source, said once for the page
    /// rather than on every row.
    fn last_checked(&self, cx: &Context<Self>) -> Option<String> {
        let newest = self
            .shown_sources(cx)
            .iter()
            .filter(|status| listed_in_settings(status))
            .filter_map(|status| status.last_check.as_ref())
            .map(|check| check.checked_at_ms)
            .filter(|checked_at_ms| *checked_at_ms > 0)
            .max()?;
        Some(checked_ago(
            newest,
            crate::features::relative_time::now_ms(cx),
        ))
    }
}

impl Render for SourcesSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch_github(window, cx);
        let github = self.github_row(cx);
        let switch = SettingRow::new("update-automatically", UPDATE_AUTOMATICALLY)
            .description(UPDATE_AUTOMATICALLY_DETAIL)
            .field(
                Switch::new("update-automatically-switch")
                    .checked(self.automatic.0)
                    .accessibility_label(UPDATE_AUTOMATICALLY)
                    .on_click(|enabled: &bool, _, cx| set_update_automatically(*enabled, cx)),
            );
        let switch_error = self.automatic.1.as_ref().map(|error| {
            settings_error(
                "update-automatically-error",
                crate::presenters::preference_error_message(error).into(),
            )
        });
        let rows = self.rows(cx);
        let load = self.sources.read(cx).load();
        let list = match load {
            SourcesLoad::NotLoaded => v_flex()
                .id("sources-loading")
                .test_support()
                .role(Role::Status)
                .aria_label(LOADING_SOURCES)
                .gap_2()
                .children((0..2).map(|_| Skeleton::new().h(px(40.))))
                .into_any_element(),
            SourcesLoad::Failed if rows.is_empty() => self.load_failed(),
            // A refresh that fails keeps the rows already shown, with Retry under them.
            SourcesLoad::Failed => v_flex()
                .gap_3()
                .children(rows)
                .child(self.read_failed())
                .into_any_element(),
            _ if rows.is_empty() => gpui_component::h_flex()
                .id("sources-empty")
                .gap_2()
                .items_center()
                .child(div().child(muted_line("sources-empty-text", NO_SOURCES, cx)))
                .child(add_from_git_button())
                .into_any_element(),
            // Another source can always be added under the ones listed.
            SourcesLoad::Ready => v_flex()
                .gap_3()
                .children(rows)
                .child(gpui_component::h_flex().child(add_from_git_button()))
                .into_any_element(),
        };
        let check_failed = self.sources.read(cx).check_failed();
        v_flex()
            .id("sources-settings")
            .gap_6()
            // The page heading already says "Sources", so this group has no title of its own.
            .child(
                settings_group("settings-section-daily-checks")
                    .child(switch)
                    .children(switch_error),
            )
            .when_some(github, |this, github| {
                this.child(settings_group("settings-section-github").child(github))
            })
            .children(super::request_rows::request_rows(
                super::request_rows::RequestList::Sources,
                &self.library,
                cx,
            ))
            .child(
                settings_group("settings-section-source-list")
                    .when_some(
                        self.last_checked(cx)
                            .filter(|_| load != SourcesLoad::Failed),
                        |this, checked| this.child(muted_line("sources-checked", checked, cx)),
                    )
                    .child(list)
                    .when(check_failed, |this| this.child(self.check_failed())),
            )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rows_name_their_address_and_confirmations_say_what_goes() {
        use super::*;
        assert_eq!(
            remove_title("acme/agent-skills"),
            "Remove acme/agent-skills?"
        );
        assert_eq!(
            remove_title("release-tools"),
            "Remove release-tools?",
            "a plugin is removed by its name"
        );
        assert_eq!(
            stop_member_title("release-notes"),
            "Stop updates to release-notes?"
        );
        for line in [
            STOP_MEMBER_DETAIL,
            action_failed_line(SourceActionFailure::StopUpdates),
            action_failed_line(SourceActionFailure::Remove),
            action_failed_line(SourceActionFailure::Pause),
            action_failed_line(SourceActionFailure::Resume),
            action_failed_line(SourceActionFailure::OpenMarketplace),
            action_failed_line(SourceActionFailure::ChangeFolder),
        ] {
            assert!(line.split_whitespace().count() <= 8, "{line}");
        }
    }

    #[test]
    fn a_source_counts_and_names_what_it_brings() {
        use super::*;
        use domain::resource::ResourceKind::{Agent, Command, Skill};
        assert_eq!(members_line([Skill]).as_deref(), Some("1 skill"));
        assert_eq!(
            members_line([Skill, Command, Skill, Skill]).as_deref(),
            Some("3 skills, 1 command")
        );
        assert_eq!(members_line([]), None);
        assert_eq!(
            members_line_label("rust-skills", "3 skills, 1 command"),
            "Show 3 skills, 1 command from rust-skills in the Library"
        );
        let member = |name: &str, kind, edited| RemovableMember {
            name: name.to_owned(),
            kind,
            edited,
        };
        assert_eq!(
            remove_members_detail(&[
                member("achievement", Command, false),
                member("coding-guidelines", Skill, true),
                member("rust-learner", Skill, false),
                member("unsafe-checker", Skill, false),
            ]),
            "It brought 3 skills and 1 command into your Library and every harness: \
             achievement, coding-guidelines (you edited it), rust-learner and unsafe-checker."
        );
        assert_eq!(
            remove_members_detail(&[member("release", Agent, false)]),
            "It brought 1 agent into your Library and every harness: release."
        );
        let many = (0..10)
            .map(|index| member(&format!("skill-{index}"), Skill, false))
            .collect::<Vec<_>>();
        assert!(
            remove_members_detail(&many).ends_with("skill-6, skill-7 and 2 more."),
            "{}",
            remove_members_detail(&many)
        );
        // Also true of one the source brought and stopped updating.
        assert_eq!(
            same_named_detail(&["lint".to_owned()]),
            "You also have a skill with the name of one of its skills that it doesn’t update: \
             lint. Removing the source leaves it."
        );
        assert_eq!(keep_members_label(1), "Keep it, stop updates");
        assert_eq!(keep_members_label(4), "Keep them, stop updates");
        assert_eq!(delete_members_label(1), "Delete it everywhere");
        assert_eq!(delete_members_label(4), "Delete 4 everywhere");
    }

    #[test]
    fn a_moved_plugin_opens_its_marketplace_from_the_row() {
        use super::*;
        use crate::routes::discover::sources::source_presenters::OPEN_MARKETPLACE;
        use crate::routes::discover::sources::sources_state::SourceCondition;
        use domain::upstream::{ProposedSource, UpstreamName, UpstreamSourceKind};
        let source = |url: &str| {
            ProposedSource::parse(url, None, None).unwrap_or_else(|error| panic!("{error}"))
        };
        let plugin = UpstreamSourceKind::Marketplace {
            catalog: source("https://github.com/acme/plugins"),
            plugin: UpstreamName::parse("release-tools").unwrap_or_else(|error| panic!("{error}")),
            location: source("https://github.com/acme/plugins"),
            definition: None,
        };
        let moved = source_line(
            &plugin,
            &SourceCondition::Moved {
                to: "github.com/other/tools".into(),
            },
            0,
        );
        assert_eq!(row_fix(&moved), Some(SourceAction::OpenMarketplace));
        assert_eq!(SourceAction::OpenMarketplace.label(), OPEN_MARKETPLACE);
        assert_eq!(
            row_fix_busy_label(SourceAction::OpenMarketplace),
            OPENING_MARKETPLACE
        );
        assert_eq!(
            row_fix(&source_line(&plugin, &SourceCondition::UpToDate, 0)),
            None
        );
        assert_eq!(
            row_fix(&source_line(&plugin, &SourceCondition::UpdateAvailable, 0)),
            Some(SourceAction::Update),
            "Settings is where a source is updated"
        );
        assert_eq!(row_fix_busy_label(SourceAction::Update), "Updating");
        for condition in [
            SourceCondition::Unavailable,
            SourceCondition::Offline { checked_at_ms: 0 },
        ] {
            assert_eq!(
                row_fix(&source_line(&plugin, &condition, 0)),
                Some(SourceAction::TryAgain),
                "an unavailable source is tried again from its row"
            );
        }
        for paused in [false, true] {
            assert!(!source_menu_items(paused).contains(&OPEN_MARKETPLACE));
        }
        assert_eq!(source_menu_items(false), [CHECK_NOW, PAUSE_UPDATES, REMOVE]);
        assert_eq!(source_menu_items(true), [CHECK_NOW, RESUME_UPDATES, REMOVE]);
    }

    #[gpui::test]
    fn the_page_title_is_not_repeated_as_a_group_title(cx: &mut gpui::TestAppContext) {
        use super::*;
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let library = LibrarySessionController::unattached(window, cx);
            SourcesSettingsView::new(library, WeakEntity::new_invalid(), cx)
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, "update-automatically");
            let repeated = gpui_base::test_support::snapshots(window)
                .into_iter()
                .filter(|node| node.label() == Some("Sources"))
                .map(|node| node.path().to_vec())
                .collect::<Vec<_>>();
            assert!(repeated.is_empty(), "repeats the page title: {repeated:?}");
        });
    }

    #[gpui::test]
    fn an_unsaved_update_automatically_says_why(cx: &mut gpui::TestAppContext) {
        use super::*;
        use desktop_app::preference_writer::set_update_automatically_with;
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let library = LibrarySessionController::unattached(window, cx);
            SourcesSettingsView::new(library, WeakEntity::new_invalid(), cx)
        });
        let error = "update-automatically-error-notice";
        for (stored, shown) in [(Err("The disk is full.".to_owned()), true), (Ok(()), false)] {
            cx.update(|_, cx| set_update_automatically_with(false, cx, move |_| stored));
            cx.run_until_parked();
            assert_eq!(crate::test_harness::drawn(error, cx), shown);
        }
    }

    #[gpui::test]
    fn an_unavailable_source_has_try_again_on_its_row(cx: &mut gpui::TestAppContext) {
        use super::*;
        use crate::routes::discover::sources::sources_state::tests::{check, status};
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|window, cx| {
            let library = LibrarySessionController::unattached(window, cx);
            SourcesSettingsView::new(library, WeakEntity::new_invalid(), cx)
        });
        let sources = view.read_with(cx, |view, _| view.sources.clone());
        sources.update(cx, |sources, cx| {
            sources.receive(
                Ok(vec![status(Some(check(
                    None,
                    Some(engine::upstream::UpdateCheckErrorKind::Unavailable),
                )))]),
                cx,
            );
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let fix = desktop_ui::rendered_node(window, ("source-row-fix", 0_usize));
            assert_eq!(fix.label(), Some("Try again acme/skills"));
            assert_eq!(fix.role(), Some(gpui::Role::Button));
            let row = desktop_ui::rendered_node(window, ("source-row", 0_usize));
            assert_eq!(
                row.label(),
                Some("acme/skills, Unavailable"),
                "the row is named without its ⚑ mark, with its status"
            );
        });
    }

    #[gpui::test]
    fn an_offered_update_is_taken_on_its_row_which_says_how_it_goes(cx: &mut gpui::TestAppContext) {
        use super::*;
        use crate::routes::discover::sources::sources_state::tests::{check, pin, status};
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|window, cx| {
            let library = LibrarySessionController::unattached(window, cx);
            SourcesSettingsView::new(library, WeakEntity::new_invalid(), cx)
        });
        let sources = view.read_with(cx, |view, _| view.sources.clone());
        let mut offered = status(Some(check(Some(pin('b')), None)));
        let changed = offered.members[0].resource_id.clone();
        if let Some(check) = offered.last_check.as_mut() {
            check.changed_members = vec![changed];
        }
        let source_id = offered.source.id.clone();
        sources.update(cx, |sources, cx| sources.receive(Ok(vec![offered]), cx));
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let update = desktop_ui::rendered_node(window, ("source-row-fix", 0_usize));
            assert_eq!(update.label(), Some("Update acme/skills"));
        });
        let busy = ("source-row-busy", 0_usize);
        assert!(!crate::test_harness::drawn(busy, cx));

        assert!(sources.update(cx, |sources, cx| sources.begin_update(&source_id, cx)));
        assert!(crate::test_harness::drawn(busy, cx), "Updating shows");

        let failed = ("source-row-failed", 0_usize);
        assert!(!crate::test_harness::drawn(failed, cx));
        sources.update(cx, |sources, cx| {
            sources.update_ended(source_id, true, cx);
        });
        assert!(!crate::test_harness::drawn(busy, cx));
        assert!(crate::test_harness::drawn(failed, cx), "a failure is said");
    }

    #[gpui::test]
    fn a_rows_count_opens_its_members_in_the_library(cx: &mut gpui::TestAppContext) {
        use super::*;
        use crate::routes::discover::sources::sources_state::tests::status;
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|window, cx| {
            let library = LibrarySessionController::unattached(window, cx);
            SourcesSettingsView::new(library, WeakEntity::new_invalid(), cx)
        });
        let shown = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = shown.clone();
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &SourcesEvent, _| {
                seen.borrow_mut().push(event.clone());
            })
        });
        let sources = view.read_with(cx, |view, _| view.sources.clone());
        sources.update(cx, |sources, cx| {
            sources.receive(Ok(vec![status(None)]), cx);
        });
        let bounds = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let link = desktop_ui::rendered_node(window, ("source-row-members", 0_usize));
            assert_eq!(link.role(), Some(gpui::Role::Button));
            assert_eq!(
                link.label(),
                Some("Show 1 skill from acme/skills in the Library")
            );
            link.bounds()
        });
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        assert_eq!(
            shown.borrow().as_slice(),
            [SourcesEvent::ShowMembers(SourceFilter {
                source_id: desktop_app::test_id("source-1"),
                name: "acme/skills".to_owned(),
            })]
        );
    }

    #[test]
    fn a_row_describes_its_full_address() {
        assert_eq!(
            super::source_row_description("Up to date", "github.com/acme/skills/notes"),
            "Up to date. github.com/acme/skills/notes"
        );
    }

    #[test]
    fn an_up_to_date_row_shows_only_its_name() {
        use super::*;
        use crate::routes::discover::sources::sources_state::SourceCondition;
        use domain::upstream::{ProposedSource, UpstreamName, UpstreamSourceKind};
        let source = |url: &str| {
            ProposedSource::parse(url, None, None).unwrap_or_else(|error| panic!("{error}"))
        };
        let plugin = UpstreamSourceKind::Marketplace {
            catalog: source("https://github.com/acme/plugins"),
            plugin: UpstreamName::parse("release-tools").unwrap_or_else(|error| panic!("{error}")),
            location: source("https://github.com/acme/plugins"),
            definition: None,
        };
        let up_to_date = settings_row_text(&source_line(&plugin, &SourceCondition::UpToDate, 0));
        assert_eq!(
            up_to_date,
            SettingsRowText {
                title: "release-tools".to_owned(),
                detail: Some("acme/plugins".to_owned()),
                name: "release-tools, Up to date".to_owned(),
            }
        );
        let unavailable =
            settings_row_text(&source_line(&plugin, &SourceCondition::Unavailable, 0));
        assert_eq!(unavailable.title, "⚑ release-tools");
        assert_eq!(
            unavailable.detail.as_deref(),
            Some("Unavailable (acme/plugins)")
        );
        assert_eq!(unavailable.name, "release-tools, Unavailable");
    }
}
